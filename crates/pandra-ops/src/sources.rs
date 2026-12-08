//! Fetching external sources: resolving them to new pins, and materializing the content their
//! pins name, from the source store first and verified against the lockfile's digest.

use std::path::Path;

use pandra_fs::Budget;
use pandra_git::{CommitId, WantRef};
use pandra_package::{Limits, Materialized, Untrusted, skill_name};
use pandra_project::{
    ArchiveError, ArchiveLimits, ComponentRef, ExternalContent, GitRef, Pin, Project, Source,
    ToResolve, charge_materialized, check_skill_key, pinned_components, read_download, url_path,
};
use pandra_protocol::{CommandLine, ComponentKind, ErrorCode, Event, Issue, Phase};
use pandra_state::{ContentKind, SourceStore};

use crate::agents::{BuildChain, LocalAgents, obtain_inherited};
use crate::error::over_budget;
use crate::mcp_registry::{materialize_registry, not_found_step};
use crate::net::{Net, naming_source};
use crate::plugin::{budget_exceeded, materialize_plugins, within_budget};
use crate::project::step_in;
use crate::{Context, OpError, Remediation};

/// The file that makes a directory an Agent Skill.
const SKILL_MD: &str = "SKILL.md";

/// The content of each external component of `project`, whose lockfile is fresh: from the
/// source store, or fetched by its pin and verified against the pinned digest, never newer
/// content, and then kept in the store.
///
/// Registry MCP servers take their pinned entries the same way, with a warning for an entry
/// fetched while deprecated, and the base its package as [`obtain_inherited`] obtains it within
/// `chain`.
///
/// # Errors
///
/// `digest_mismatch` when fetched content differs from its pin, `revision_not_found` with the
/// command that upgrades the pin, and the errors of fetching, naming the source.
pub(crate) async fn materialize(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    chain: &BuildChain,
    local_agents: LocalAgents,
    budget: &mut Budget,
) -> Result<(ExternalContent, Vec<Issue>), OpError> {
    let store = SourceStore::open(cx.dirs());
    let mut external = ExternalContent::within(Limits::default());
    for (component, source, pin) in pinned_components(project.definition(), project.lockfile()) {
        // A fresh lockfile pins every external component.
        let Some(pin) = pin else { continue };
        cx.cancel().check()?;
        let read = pinned_content(cx, net, project.dir(), &component, source, &pin, budget).await?;
        if read.fetched {
            store.put(&read.content)?;
        }
        external.insert(component, read.content)?;
    }
    // The operation's one source-reading budget, which every base of the chain shares, for every
    // source read, the plugins and the base; what is packaged is bounded by `external`'s.
    materialize_plugins(cx, net, project, &mut external, budget).await?;
    Box::pin(obtain_inherited(
        cx,
        net,
        project,
        chain,
        local_agents,
        &mut external,
        budget,
    ))
    .await?;
    let mut warnings = Vec::new();
    for locked in project
        .lockfile()
        .map_or(&[][..], |l| l.mcp_servers.as_slice())
    {
        cx.cancel().check()?;
        let step = not_found_step(cx, project.dir(), project.definition(), &locked.name);
        let content =
            materialize_registry(cx, net, locked, project.dir(), step, &mut warnings, budget)
                .await?;
        let component = ComponentRef::McpServer {
            name: locked.name.clone(),
        };
        external.insert(component, content)?;
    }
    Ok((external, warnings))
}

/// Content read at a pin, and whether it was fetched rather than taken from the source store.
#[derive(Debug)]
pub(crate) struct PinnedContent {
    /// The content, verified against the pin's digest.
    pub(crate) content: Materialized,
    /// Whether it was fetched, so that the caller keeps it in the store.
    pub(crate) fetched: bool,
}

/// The content `pin` names for `component` of the project in `dir`, declared as `source`: from
/// the source store by its digest, unless the source is a declared download, or fetched by the
/// pin and verified against its digest; read within what is left of `budget` and charged to it.
/// It keeps nothing.
///
/// # Errors
///
/// `digest_mismatch` when fetched content differs from its pin, `revision_not_found` with the
/// command that upgrades the pin, `package_too_large` when the content passes what is left of
/// `budget`, and the errors of fetching, naming the source.
pub(crate) async fn pinned_content(
    cx: &Context,
    net: &Net<'_>,
    dir: &Path,
    component: &ComponentRef,
    source: &Source,
    pin: &Pin,
    budget: &mut Budget,
) -> Result<PinnedContent, OpError> {
    let stored = if declared_download(source) {
        None
    } else {
        SourceStore::open(cx.dirs()).get(
            &pin.digest,
            content_kind(component),
            &within_budget(budget),
        )?
    };
    let shown = Source::shown(source);
    let what = Untrusted(&shown).to_string();
    let fetched = stored.is_none();
    let content = if let Some(content) = stored {
        content
    } else {
        cx.emit(Event::Progress {
            phase: Phase::Fetching,
            subject: Some(shown.clone()),
        });
        let content = fetch_pinned(net, source, pin, &within_budget(budget))
            .await
            .map_err(|error| {
                let error = budget_exceeded(naming_source(error, &shown), budget, &what);
                upgrade_remedy(cx, dir, error, component, source)
            })?;
        if content.digest() != pin.digest {
            return Err(OpError::new(
                ErrorCode::DigestMismatch,
                format!(
                    "{} no longer has the content pandra.lock pins ({}, not {})",
                    Untrusted(&shown),
                    content.digest(),
                    pin.digest
                ),
            ));
        }
        content
    };
    charge_materialized(&content, budget).map_err(|error| over_budget(error, &what))?;
    Ok(PinnedContent { content, fetched })
}

/// Whether `source` is a download the definition declares by `sha256`. The store is keyed by the
/// content's digest, so it cannot show that the content came from that download; the download,
/// kept by that SHA-256, can, so such a source is never taken from the store.
pub(crate) fn declared_download(source: &Source) -> bool {
    matches!(
        source,
        Source::Https {
            sha256: Some(_),
            ..
        }
    )
}

/// Resolves `source` to the newest content its ref names, read within what is left of `budget`
/// and charged to it, checks that it is what `to.component` takes, keeps it in the source store,
/// and returns its pin.
///
/// # Errors
///
/// `source_invalid` when a skill is not a directory with a valid `SKILL.md` or a part is not a
/// file, and with the issue `skill_name_mismatch` when a skill's `SKILL.md` names another skill
/// than its key; `package_too_large` when the content passes what is left of `budget`; and the
/// errors of fetching, naming the source.
pub(crate) async fn resolve_source(
    cx: &Context,
    net: &Net<'_>,
    to: &ToResolve,
    source: &Source,
    budget: &mut Budget,
) -> Result<Pin, OpError> {
    let shown = Source::shown(source);
    let what = Untrusted(&shown).to_string();
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(shown.clone()),
    });
    let (content, revision) = fetch_latest(net, source, &within_budget(budget))
        .await
        .map_err(|error| budget_exceeded(naming_source(error, &shown), budget, &what))?;
    let skill_name = check_kind(content_kind(&to.component), &content, &shown)?;
    // The name is checked before the content is kept, so a refusal leaves nothing behind.
    if let (ComponentRef::Skill { name: key }, Some(name)) = (&to.component, &skill_name) {
        check_skill_key(key, name, to.location)?;
    }
    charge_materialized(&content, budget).map_err(|error| over_budget(error, &what))?;
    SourceStore::open(cx.dirs()).put(&content)?;
    Ok(source_pin(revision, &content))
}

/// The lockfile pin of a source's `content`, read at `revision`, the commit of a Git source: the
/// one place a new pin and the rewrite of an older lockfile build an entry from what was read.
pub(crate) fn source_pin(revision: Option<CommitId>, content: &Materialized) -> Pin {
    Pin {
        revision,
        digest: content.digest(),
        registry: None,
    }
}

/// Whether a component's content is a directory or a file.
pub(crate) fn content_kind(component: &ComponentRef) -> ContentKind {
    match component {
        // A plugin's content is its skills' directories.
        ComponentRef::Skill { .. } | ComponentRef::Plugin { .. } => ContentKind::Dir,
        ComponentRef::Instructions { .. }
        | ComponentRef::Prompt
        | ComponentRef::McpServer { .. } => ContentKind::File,
        ComponentRef::Base => unreachable!("the base is pinned by its own entry"),
        ComponentRef::Hook { .. } => unreachable!("a hook has no source"),
    }
}

/// Whether a component of `kind` is a directory or a file.
pub(crate) fn kind_of(kind: ComponentKind) -> ContentKind {
    match kind {
        ComponentKind::Skill | ComponentKind::McpServer | ComponentKind::Plugin => ContentKind::Dir,
        ComponentKind::Instructions | ComponentKind::Prompt => ContentKind::File,
        ComponentKind::Base => unreachable!("add takes --base before it reads a source"),
        ComponentKind::Hook => unreachable!("add takes --hook before it reads a source"),
    }
}

/// Checks that `content` is what a component stored as `kind` takes, and returns a skill's name.
pub(crate) fn check_kind(
    kind: ContentKind,
    content: &Materialized,
    shown: &str,
) -> Result<Option<pandra_package::SkillName>, OpError> {
    let invalid = |what: &str| {
        OpError::new(
            ErrorCode::SourceInvalid,
            format!("{} {what}", Untrusted(shown)),
        )
    };
    match (kind, content) {
        (ContentKind::Dir, Materialized::Dir(tree)) => skill_name_of(tree)
            .map(Some)
            .map_err(|reason| invalid(&reason)),
        (ContentKind::Dir, Materialized::File(_)) => {
            Err(invalid("is a file, and a skill is a directory"))
        }
        (ContentKind::File, Materialized::File(_)) => Ok(None),
        (ContentKind::File, Materialized::Dir(_)) => Err(invalid("is a directory, not a file")),
    }
}

/// The name a skill directory's `SKILL.md` gives, or why the directory is not a skill.
pub(crate) fn skill_name_of(
    tree: &pandra_package::Tree,
) -> Result<pandra_package::SkillName, String> {
    let skill_md = tree
        .file(SKILL_MD)
        .ok_or("is not a skill directory, which holds a SKILL.md file")?;
    skill_name(skill_md.contents()).map_err(|error| format!("has an invalid SKILL.md: {error}"))
}

/// Fetches the newest content `source`'s ref names, with the commit of a Git source.
pub(crate) async fn fetch_latest(
    net: &Net<'_>,
    source: &Source,
    limits: &Limits,
) -> Result<(Materialized, Option<CommitId>), OpError> {
    let (content, revision, _) = fetch_latest_named(net, source, limits).await?;
    Ok((content, revision))
}

/// Fetches as [`fetch_latest`] does, with the full name of the ref a Git source's commit was
/// resolved from, such as `refs/heads/main` for the default branch.
pub(crate) async fn fetch_latest_named(
    net: &Net<'_>,
    source: &Source,
    limits: &Limits,
) -> Result<(Materialized, Option<CommitId>, Option<String>), OpError> {
    match source {
        Source::Git { url, path, git_ref } => {
            let fetcher = net.fetcher();
            let want = want_ref(git_ref.as_ref())?;
            let (commit, name) = fetcher.resolve_named(url, &want).await?;
            let fallback = git_ref.is_some().then_some(&want);
            let content = fetcher
                .fetch(url, &commit, fallback)
                .await?
                .select(path.as_deref(), limits)?;
            Ok((content, Some(commit), name))
        }
        Source::Https { url, path, sha256 } => Ok((
            download(net, url, path.as_deref(), sha256.as_deref(), limits).await?,
            None,
            None,
        )),
        Source::Local { path } => Err(OpError::new(
            ErrorCode::SourceInvalid,
            format!("{} is a local path, which is not fetched", Untrusted(path)),
        )),
        Source::Oci { written, .. } => Err(OpError::new(
            ErrorCode::SourceInvalid,
            format!(
                "{} is an agent's package, which only `[base]` takes",
                Untrusted(written)
            ),
        )),
    }
}

/// Fetches the content `pin` names: the pinned commit of a Git source, with the declared ref
/// as the fallback that tells a moved pin from a network failure, or the HTTPS download.
pub(crate) async fn fetch_pinned(
    net: &Net<'_>,
    source: &Source,
    pin: &Pin,
    limits: &Limits,
) -> Result<Materialized, OpError> {
    fetch_at(net, source, pin.revision.as_ref(), limits).await
}

/// Fetches `source` at `revision`, the commit of a Git source, or the download of an HTTPS one,
/// which `download` checks against a declared `sha256`.
pub(crate) async fn fetch_at(
    net: &Net<'_>,
    source: &Source,
    revision: Option<&CommitId>,
    limits: &Limits,
) -> Result<Materialized, OpError> {
    match (source, revision) {
        (Source::Git { url, path, git_ref }, Some(commit)) => {
            let fetcher = net.fetcher();
            let fallback = git_ref
                .as_ref()
                .map(|git_ref| want_ref(Some(git_ref)))
                .transpose()?;
            Ok(fetcher
                .fetch(url, commit, fallback.as_ref())
                .await?
                .select(path.as_deref(), limits)?)
        }
        (Source::Https { url, path, sha256 }, _) => {
            download(net, url, path.as_deref(), sha256.as_deref(), limits).await
        }
        _ => Err(OpError::new(
            ErrorCode::LockfileStale,
            "pandra.lock pins a Git source without its commit",
        )),
    }
}

/// Downloads `url` and reads the member `path` of it.
async fn download(
    net: &Net<'_>,
    url: &str,
    path: Option<&str>,
    sha256: Option<&str>,
    limits: &Limits,
) -> Result<Materialized, OpError> {
    let expected = sha256.map(parse_sha256_hex).transpose()?;
    let bytes = net.download(url, expected).await?;
    Ok(read_download(
        &bytes,
        url_path(url),
        path,
        &ArchiveLimits::default(),
        limits,
    )?)
}

/// The ref to resolve for a declared ref; the default branch without one.
pub(crate) fn want_ref(git_ref: Option<&GitRef>) -> Result<WantRef, OpError> {
    Ok(match git_ref {
        None => WantRef::DefaultBranch,
        Some(GitRef::Tag(tag)) => WantRef::Tag(tag.clone()),
        Some(GitRef::Branch(branch)) => WantRef::Branch(branch.clone()),
        Some(GitRef::Rev(rev)) => WantRef::Rev(rev.parse().map_err(|_| {
            OpError::new(
                ErrorCode::UsageError,
                format!("{} is not a full commit", Untrusted(rev)),
            )
        })?),
    })
}

/// Reads a `sha256` the definition validated: 64 lowercase hexadecimal characters.
pub(crate) fn parse_sha256_hex(hex: &str) -> Result<[u8; 32], OpError> {
    format!("sha256:{hex}")
        .parse::<pandra_package::Digest>()
        .map(|digest| *digest.as_bytes())
        .map_err(|_| {
            OpError::new(
                ErrorCode::UsageError,
                format!("{} is not a SHA-256 in hexadecimal", Untrusted(hex)),
            )
        })
}

/// `error` with the command that pins `component` of the project in `dir` again when its pinned
/// commit is gone.
pub(crate) fn upgrade_remedy(
    cx: &Context,
    dir: &Path,
    error: OpError,
    component: &ComponentRef,
    source: &Source,
) -> OpError {
    if error.code() != ErrorCode::RevisionNotFound {
        return error;
    }
    let command = match component {
        ComponentRef::Skill { name } => {
            CommandLine::new(["pandra", "lock", "--upgrade", name.as_str()])
        }
        ComponentRef::Instructions { .. } => {
            // The URL with the member path, so that two sources of one file name stay apart.
            let name = Source::shown(source);
            CommandLine::new(["pandra", "lock", "--upgrade", "--instructions", &name])
        }
        ComponentRef::Prompt | ComponentRef::McpServer { .. } => {
            CommandLine::new(["pandra", "lock", "--upgrade", "--prompt"])
        }
        ComponentRef::Plugin { name } => {
            CommandLine::new(["pandra", "lock", "--upgrade", "--plugin", name.as_str()])
        }
        ComponentRef::Base => CommandLine::new(["pandra", "lock", "--upgrade", "--base"]),
        ComponentRef::Hook { .. } => unreachable!("a hook has no source"),
    };
    error.with_remediation(Remediation {
        command,
        // Pinning what upstream holds now accepts rewritten content, which a person decides.
        needs_user: true,
        description: step_in(cx, dir, "pin the source again to what its ref names now"),
    })
}

impl From<ArchiveError> for OpError {
    fn from(error: ArchiveError) -> Self {
        let code = match &error {
            ArchiveError::Invalid { .. } | ArchiveError::Unsafe { .. } => ErrorCode::ArchiveInvalid,
            ArchiveError::TooLarge | ArchiveError::TooManyEntries => ErrorCode::SourceTooLarge,
            ArchiveError::MemberNotFound { .. }
            | ArchiveError::MemberWithFile
            | ArchiveError::Links { .. }
            | ArchiveError::SelectedLink { .. }
            | ArchiveError::InvalidName { .. } => ErrorCode::SourceInvalid,
        };
        Self::new(code, error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use pandra_project::{ComponentSelector, Definition, select_components};
    use pandra_protocol::ReservedEnv;

    use pandra_project::Content;
    use pandra_test_support::{TempDir, hermetic_env};

    use super::*;
    use crate::testing::ContextBuilder;

    #[test]
    fn the_moved_pin_step_selects_its_instructions() {
        let definition = Definition::parse(
            "name = \"a\"\n\
             [[instructions]]\ngit = \"https://github.com/acme/a\"\npath = \"instructions.md\"\n\
             [[instructions]]\ngit = \"https://github.com/acme/b\"\npath = \"instructions.md\"\n",
            &ReservedEnv::pandra(),
        )
        .expect("a valid definition");
        let component = ComponentRef::Instructions { index: 1 };
        let Content::Source(source) = &definition.instructions()[1].content else {
            panic!("an external source");
        };
        let temp = TempDir::new();
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set");
        let error = upgrade_remedy(
            &cx,
            temp.path(),
            OpError::new(ErrorCode::RevisionNotFound, "gone"),
            &component,
            source,
        );

        let step = &error.to_error_object().remediation[0];
        let selector = step
            .command
            .as_deref()
            .unwrap_or_default()
            .strip_prefix("pandra lock --upgrade --instructions ")
            .expect("the selector");
        assert_eq!(
            select_components(
                &definition,
                &ComponentSelector::Instructions(selector.to_owned()),
            ),
            Ok(vec![component])
        );
    }
}
