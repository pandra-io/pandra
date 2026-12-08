//! Pulling a Git project: resolving its ref to a commit, writing the commit's project directory
//! into a temporary directory, building it from its lockfile with the source's provenance, and
//! recording the commit.

use std::fs;
use std::mem::DropGuard;

use pandra_fs::Budget;
use pandra_fs::remove_tree;
use pandra_git::{CommitId, FetchedCommit, RemoteRefs, WantRef};
use pandra_package::{
    Digest, Escaped, Package, PackagePath, SourceProvenance, Tree, Untrusted, file_system_key,
};
use pandra_project::{Confinement, SourceInput, charge_tree, provenance_uri};
use pandra_protocol::{ErrorCode, GitReference, Identity, Timestamp};
use pandra_state::{FetchHolder, RecordedFetch, RemoteRef, Store};
use serde_json::json;

use super::{
    Before, Fetched, HeldCopy, Recording, admit_held, before_fetching, check_registry_names,
    digest_mismatch, held_copy, keep_as, readable, store_fetched,
};
use crate::agents::BuildChain;
use crate::net::{FETCH_PREFIX, Net, naming_source};
use crate::plugin::left;
use crate::project::{BuiltProject, LockfileMode, build_chained};
use crate::{Context, OpError};

/// How many tag and branch names an unknown ref's error lists.
const LISTED_REFS: usize = 20;

/// The ref of a Git reference as the fetcher wants it: a full ref name as given, no ref as the
/// default branch, and another name as the tag or the branch of that name, among the `refs` of
/// `repository`, which an unknown name's error names. A commit never comes here: the reference
/// record classifies it as a pin first.
///
/// # Errors
///
/// `ref_ambiguous` for a name that is both a tag and a branch, and `ref_not_found` for a name
/// that is neither or a full ref name that is neither a tag nor a branch.
pub(crate) fn want_ref(
    git_ref: Option<&str>,
    refs: &RemoteRefs,
    repository: &str,
) -> Result<WantRef, OpError> {
    let Some(name) = git_ref else {
        return Ok(WantRef::DefaultBranch);
    };
    if let Some(tag) = name.strip_prefix("refs/tags/") {
        return Ok(WantRef::Tag(tag.to_owned()));
    }
    if let Some(branch) = name.strip_prefix("refs/heads/") {
        return Ok(WantRef::Branch(branch.to_owned()));
    }
    if name.starts_with("refs/") {
        return Err(OpError::new(
            ErrorCode::RefNotFound,
            format!(
                "`{}` is neither a tag nor a branch; pull a ref under refs/tags/ or refs/heads/",
                Untrusted(name)
            ),
        ));
    }
    let in_tags = refs.tags.iter().any(|(tag, _)| tag == name);
    let in_branches = refs.branches.iter().any(|(branch, _)| branch == name);
    match (in_tags, in_branches) {
        (true, true) => Err(OpError::new(
            ErrorCode::RefAmbiguous,
            format!(
                "`@{0}` names both a tag and a branch; use `@refs/tags/{0}` or `@refs/heads/{0}`",
                Untrusted(name)
            ),
        )
        .with_details(json!({
            "ref": name,
            "candidates": [format!("refs/tags/{name}"), format!("refs/heads/{name}")],
        }))),
        (true, false) => Ok(WantRef::Tag(name.to_owned())),
        (false, true) => Ok(WantRef::Branch(name.to_owned())),
        (false, false) => {
            let known: Vec<&str> = refs
                .tags
                .iter()
                .chain(&refs.branches)
                .map(|(name, _)| name.as_str())
                .take(LISTED_REFS)
                .collect();
            Err(OpError::new(
                ErrorCode::RefNotFound,
                format!(
                    "the repository {} has no tag or branch `{}`",
                    Untrusted(repository),
                    Untrusted(name)
                ),
            )
            .with_details(json!({ "ref": name, "known": known, "repository": repository })))
        }
    }
}

/// What a lockfile pins for a Git base that a project builds on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LockedAgentPin<'a> {
    /// The package's digest, which the commit must build.
    pub(crate) digest: &'a Digest,
    /// The ref the definition declares, which tells a pinned commit that is gone from a network
    /// failure, as `fetch_pinned` does for a skill.
    pub(crate) declared: Option<&'a WantRef>,
    /// The lockfile that pins it, which a mismatch names.
    pub(crate) lockfile: &'a str,
}

impl LockedAgentPin<'_> {
    /// The error for `source` building `built` rather than the pinned package.
    fn mismatch(&self, source: &str, built: &Digest) -> OpError {
        digest_mismatch(source, built, self.digest, self.lockfile)
    }
}

/// Fetches the Git project `reference` names, builds it from its lockfile with the source's
/// provenance, and stores it, or finds it in the store. A package it builds that has another
/// digest than the locked one is refused before anything of it is stored. `source`, a base's
/// source as its definition writes it, names the fetch in its progress and offline refusal. A
/// package taken from the store without a build is passed to `admit` with `budget` before
/// anything records it, as a build charges its checkout to `budget`.
///
/// # Errors
///
/// `offline_unavailable` with `--offline` unless a pinned commit is recorded, `project_not_found`
/// when the commit has no project at the subdirectory, the lockfile errors (for the project's
/// author), `store_corrupt` when the store's copy of the built digest cannot be read, and the
/// errors of the Git server and the build, and `admit`'s.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a part of the request"
)]
pub(crate) async fn pull_git(
    cx: &Context,
    net: &Net<'_>,
    reference: &GitReference,
    locked: Option<LockedAgentPin<'_>>,
    recorded: Option<RemoteRef>,
    source: Option<&str>,
    chain: &BuildChain,
    budget: &mut Budget,
    recording: Recording,
    holder: &FetchHolder,
    admit: impl FnOnce(&Package, &mut Budget) -> Result<(), OpError>,
) -> Result<Fetched, OpError> {
    let identity = Identity::of_git(reference);
    let remote = RemoteRef::of_git(reference);
    // A ref fetched under another spelling than the user's is recorded as the user wrote it, so
    // that `agent remove` of that reference finds it; a pin is looked up by itself.
    let key = recorded.unwrap_or_else(|| remote.clone());
    let lookup = if remote.is_pinned() { &remote } else { &key };
    let text = reference_text(&identity, reference);
    let store = Store::open(cx.dirs())?;
    let known = match before_fetching(cx, &store, &identity, lookup, &text, source, holder)? {
        Before::Done(fetched) => {
            // Compared before `keep`, which may write a reference record.
            if let Some(locked) = locked
                && fetched.digest != *locked.digest
            {
                return Err(locked.mismatch(&text, &fetched.digest));
            }
            admit_held(&fetched, |package| admit(package, budget))?;
            return keep_as(cx, &store, fetched, (lookup, &key), recording, holder).await;
        }
        Before::Fetch(known) => known,
    };
    let fetcher = net.fetcher();
    let url = &reference.repository;
    let named = |error: OpError| match source {
        // A base is named by its source as the definition writes it, its path included.
        Some(source) => naming_source(error, source),
        // `pandra pull` keeps the repository a failed fetch names.
        None if error.message().starts_with(FETCH_PREFIX) => error,
        None => naming_source(error, &text),
    };
    let (want, listing) = if let RemoteRef::PinnedCommit(commit) = &remote {
        let commit = CommitId::try_new(commit).expect("a pinned commit is a commit id");
        (WantRef::Rev(commit), None)
    } else {
        let refs = fetcher
            .list_refs(url)
            .await
            .map_err(|error| named(error.into()))?;
        (
            want_ref(reference.git_ref.as_deref(), &refs, url.as_written())?,
            Some(refs),
        )
    };
    // The listing that decided the ref also gives its commit; only a commit needs neither.
    let listed = match &want {
        WantRef::Rev(commit) => Some(commit.clone()),
        want => listing.as_ref().and_then(|refs| refs.find(want)).cloned(),
    };
    let commit = match listed {
        Some(commit) => commit,
        None => fetcher
            .resolve(url, &want)
            .await
            .map_err(|error| named(error.into()))?,
    };
    if let Some(reused) = held_commit(&store, &identity, known, &commit, holder)? {
        admit_held(&reused, |package| admit(package, budget))?;
        return keep_as(cx, &store, reused, (lookup, &key), recording, holder).await;
    }
    let fallback = match &want {
        // A pinned commit that the declared ref no longer names is gone, not unreachable.
        WantRef::Rev(_) => locked.and_then(|locked| locked.declared),
        want => Some(want),
    };
    let checkout = fetcher
        .fetch(url, &commit, fallback)
        .await
        .map_err(|error| named(error.into()))?;
    let built = build_commit(cx, &checkout, reference, (&commit, &text), chain, budget)
        .await
        .map_err(for_the_author)?;
    let digest = built.artifact.digest();
    if let Some(locked) = locked
        && digest != *locked.digest
    {
        return Err(locked.mismatch(&text, &digest));
    }
    if let HeldCopy::Unreadable(error) = held_copy(cx, &store, &digest, &text)? {
        return Err(error);
    }
    let (registry_names, registry_warnings) =
        check_registry_names(cx, net, &built.package, &text).await?;
    let name = Some(built.package.manifest().name.clone());
    let stored = store_fetched(
        cx,
        built.package,
        RecordedFetch {
            identity,
            reference: key,
            digest,
            name,
            commit: Some(commit.to_string()),
            now: Timestamp::from_system_time(cx.clock().now()),
            registry_names,
            holder: holder.clone(),
        },
        recording,
    )
    .await?;
    // What the build warned about, such as a deprecated MCP Registry version it fetched, then
    // what the registry check found, then what recording the fetch found.
    let mut warnings = built.warnings;
    warnings.extend(registry_warnings);
    warnings.extend(stored.warnings);
    Ok(Fetched { warnings, ..stored })
}

/// The package of `commit` that needs no build, since the store holds it and it reads, whatever
/// holds it: `known`, what the reference named before, when it is that commit's, else another
/// fetch entry of the commit.
///
/// # Errors
///
/// The errors of reading the record and the package.
fn held_commit(
    store: &Store,
    identity: &Identity,
    known: Option<Fetched>,
    commit: &CommitId,
    holder: &FetchHolder,
) -> Result<Option<Fetched>, OpError> {
    let held = match known {
        Some(known) if known.commit.as_deref() == Some(commit.as_str()) => Some(known),
        _ => {
            let pinned = RemoteRef::PinnedCommit(commit.to_string());
            // Found by the commit, so the reference itself is not recorded for `holder` yet.
            super::recorded(store, identity, &pinned, holder)?.map(|found| Fetched {
                keyed: false,
                ..found
            })
        }
    };
    match held {
        Some(held) => readable(held),
        None => Ok(None),
    }
}

/// Writes the fetched `checkout` into a temporary directory, builds the project at
/// `reference`'s subdirectory from its lockfile with the provenance of `commit`, its local paths
/// confined to the repository, as part of `chain` when it is a base, and removes the directory
/// again.
async fn build_commit(
    cx: &Context,
    checkout: &FetchedCommit,
    reference: &GitReference,
    (commit, text): (&CommitId, &str),
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<BuiltProject, OpError> {
    let url = &reference.repository;
    let subdir = reference.subdir.as_deref();
    // The whole repository, so that agents side by side in it build on each other; what a
    // package cannot hold is left out and refused only where the build reads it.
    let (tree, unheld) = checkout
        .select_repository(&left(budget))
        .map_err(|error| naming_source(error.into(), text))?;
    // The selection is read within what is left of the operation's budget, which a chain of
    // bases shares.
    charge_tree(&tree, budget)?;
    let definition = subdir.map_or_else(
        || "pandra.toml".to_owned(),
        |subdir| format!("{subdir}/pandra.toml"),
    );
    if tree.file(&definition).is_none() {
        return Err(OpError::new(
            ErrorCode::ProjectNotFound,
            match subdir {
                Some(subdir) => format!(
                    "`{}` of {} has no pandra.toml",
                    Untrusted(subdir),
                    Untrusted(url.as_written())
                ),
                None => format!(
                    "{} has no pandra.toml at its root",
                    Untrusted(url.as_written())
                ),
            },
        ));
    }
    refuse_git_dirs(&tree, text)?;
    // The temporary checkout is removed on every exit: a result, an error, a cancelled future,
    // or a panic.
    let dir = DropGuard::new(
        Store::open(cx.dirs())?.write_temporary("pull", &tree)?,
        |dir| {
            let _ = remove_tree(&dir);
        },
    );
    // The build reads the written files; the selection is not held while a base nests its own.
    drop(tree);
    // Canonical, as the project directory the paths are compared with is.
    let boundary = fs::canonicalize(&*dir).map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot read {}: {error}", Escaped(dir.display())),
        )
    })?;
    let project_dir = subdir.map_or_else(|| dir.to_path_buf(), |subdir| dir.join(subdir));
    let source = provenance_uri(url.as_written()).map(|uri| SourceProvenance {
        uri,
        revision: commit.to_string(),
        path: reference.subdir.clone(),
    });
    Box::pin(build_chained(
        cx,
        &project_dir,
        LockfileMode::Frozen,
        SourceInput::Given(source.as_ref()),
        Some(&Confinement { boundary, unheld }),
        chain,
        budget,
    ))
    .await
}

/// The first entry of `tree` with a segment that a file system may store as `.git`, compared as
/// [`file_system_key`] gives it. Git itself refuses only the HFS+ and NTFS spellings in a tree it
/// checks out, and the key also finds those with any other default-ignorable code point: written
/// into a directory, such an entry would make a `git` run there read a repository and
/// configuration the tree chose, which can name programs Git runs.
pub(crate) fn git_entry(tree: &Tree) -> Option<&PackagePath> {
    tree.iter().map(|(path, _)| path).find(|path| {
        file_system_key(path.as_str())
            .split('/')
            .any(|segment| segment == ".git")
    })
}

/// Refuses a tree with an entry that [`git_entry`] finds: written into the checkout, it would
/// make the build's `git` commands read it.
fn refuse_git_dirs(tree: &Tree, text: &str) -> Result<(), OpError> {
    match git_entry(tree) {
        Some(path) => Err(OpError::new(
            ErrorCode::SourceInvalid,
            format!(
                "{} holds `{}`, which a pulled project cannot contain",
                Untrusted(text),
                Untrusted(path.as_str())
            ),
        )),
        None => Ok(()),
    }
}

/// An error building a pulled project is for its author: `pull` has no `--lock-update`, and the
/// steps a build suggests edit the project in the current directory, not the pulled one. A
/// lockfile error says so.
fn for_the_author(error: OpError) -> OpError {
    let error = error.without_remediation().without_renames();
    match error.code() {
        ErrorCode::LockfileStale | ErrorCode::LockfileMissing => {
            let message = format!(
                "{}; the project's author has to update pandra.lock",
                error.message()
            );
            error.with_message(message)
        }
        _ => error,
    }
}

/// The reference as the user would type it again: the identity and the ref.
fn reference_text(identity: &Identity, reference: &GitReference) -> String {
    match &reference.git_ref {
        Some(git_ref) => format!("{identity}@{git_ref}"),
        None => identity.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(digit: char) -> CommitId {
        CommitId::try_new(&digit.to_string().repeat(40)).expect("a commit id")
    }

    #[test]
    fn want_ref_table() {
        let refs = RemoteRefs {
            head: Some("main".into()),
            tags: vec![("v1".into(), commit('1')), ("both".into(), commit('2'))],
            branches: vec![
                ("main".into(), commit('3')),
                ("both".into(), commit('4')),
                ("feature/x".into(), commit('5')),
            ],
        };
        let rows: [(&str, Option<&str>, Result<WantRef, ErrorCode>); 8] = [
            (
                "full tag",
                Some("refs/tags/v1"),
                Ok(WantRef::Tag("v1".into())),
            ),
            (
                "full branch",
                Some("refs/heads/feature/x"),
                Ok(WantRef::Branch("feature/x".into())),
            ),
            ("tag", Some("v1"), Ok(WantRef::Tag("v1".into()))),
            ("branch", Some("main"), Ok(WantRef::Branch("main".into()))),
            (
                "branch with a slash",
                Some("feature/x"),
                Ok(WantRef::Branch("feature/x".into())),
            ),
            ("both", Some("both"), Err(ErrorCode::RefAmbiguous)),
            ("default", None, Ok(WantRef::DefaultBranch)),
            ("unknown", Some("nope"), Err(ErrorCode::RefNotFound)),
        ];
        for (name, input, expected) in rows {
            let actual =
                want_ref(input, &refs, "https://git.example/r").map_err(|error| error.code());
            assert_eq!(actual, expected, "{name}");
        }
        let many = RemoteRefs {
            head: None,
            tags: (0..21).map(|n| (format!("t{n}"), commit('1'))).collect(),
            branches: Vec::new(),
        };
        let unknown = want_ref(Some("nope"), &many, "https://git.example/r").expect_err("unknown");
        let known = &unknown.to_error_object().details.expect("details")["known"];
        assert_eq!(known.as_array().map(Vec::len), Some(20));
        assert_eq!(known[0], "t0", "the first names are kept");
        let ambiguous =
            want_ref(Some("both"), &refs, "https://git.example/r").expect_err("ambiguous");
        assert_eq!(
            ambiguous.to_error_object().details.expect("details")["candidates"],
            serde_json::json!(["refs/tags/both", "refs/heads/both"])
        );
    }
}
