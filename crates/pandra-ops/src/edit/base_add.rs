//! `pandra add --base`: writing `[base]` and pinning the agent it names, with every refusal made
//! before either file is written.

use pandra_project::{
    AddInput, BaseReport, Location, LockMode, LockedBase, Project, Source, base_report,
};
use pandra_protocol::{
    AddDocument, BaseReportDocument, ComponentChange, ComponentKind, ComponentUpdate, ErrorCode,
    Issue, Reference, SCHEMA_VERSION, SkillTools,
};

use super::plugin_add::{resolve_git_ref, shadowed_tag_warning};
use super::{AddRequest, AddSource, add_input, open_definition, relative_to, write_edit};
use crate::agents::{
    AgentPin, BuildChain, ObtainedAgent, base_document, base_update, obtain_agent,
};
use crate::harness::RESERVED_ENV;
use crate::lock::{PinnedBase, Prepinned, git_ref_text, resolve_lockfile};
use crate::net::Net;
use crate::project::lock_project;
use crate::pull::without_tag;
use crate::{Context, OpError};

/// What a `--base` argument names.
enum BaseInput {
    /// An OCI reference: a package.
    Package(Source),
    /// A path or a Git reference: a project.
    Project(AddInput),
}

/// Sets the base of `pandra.toml` in the current directory and brings `pandra.lock` up to date.
///
/// # Errors
///
/// `reference_without_tag` for an OCI reference with neither a tag nor a digest, `usage_error`
/// for a download, `project_not_found`, `excluded_not_found` for an exclusion the new base lacks,
/// and the errors of obtaining the base, locking, and writing.
pub(crate) async fn add_base(cx: &Context, request: &AddRequest) -> Result<AddDocument, OpError> {
    // The input is read before the project's lock, as `add` reads its input first.
    let input = base_input(cx, request)?;
    let dir = cx.current_dir();
    let (_lock, project) = lock_project(cx, dir).await?;
    let (text, mut edit) = open_definition(dir)?;
    let net = Net::new(cx);
    let mut warnings = Vec::new();
    let mut prepinned = Prepinned::new(cx);

    let (source, commit) = base_source(cx, &net, &project, input, &mut warnings).await?;

    // `Project::open` made the directory canonical.
    let chain = BuildChain::default().entering(project.dir())?;
    let pin = match &commit {
        // The commit the ref named is the one built.
        Some(commit) => AgentPin::Commit(commit),
        None => AgentPin::Latest,
    };
    let obtained = obtain_agent(
        cx,
        &net,
        &project,
        &source,
        Location::START,
        pin,
        &chain,
        &mut prepinned.budget,
    )
    .await?;

    // The definition as it will be, checked before anything is written.
    edit.set_base(&source);
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let entry = edited_project
        .definition()
        .base()
        .expect("the edit set the base");
    let report = base_report(edited_project.definition(), entry, &obtained.package)?;

    let locked = source.is_external().then(|| LockedBase {
        source: source.clone(),
        revision: obtained.revision.clone(),
        digest: obtained.digest,
        location: Location::START,
    });
    // What `resolve_lockfile` does not report: a local base has no entry, and an unchanged one
    // was not pinned again.
    let (shown, local_tools) = unreported(&source, &report, &obtained);
    let (added, updated, unchanged) = table_change(&project, &source, &obtained);
    prepinned.base = Some(PinnedBase {
        locked,
        package: obtained.package,
        record: obtained.record,
    });
    let pending = Box::pin(resolve_lockfile(
        cx,
        &net,
        &edited_project,
        &LockMode::Sync,
        prepinned,
    ))
    .await?;
    let update = write_edit(cx, dir, &text, &edited, pending).await?;

    Ok(AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added,
        updated,
        unchanged,
        lockfile: update.changes,
        skills: update.skills.into_iter().chain(local_tools).collect(),
        plugins: update.plugins,
        previous_unavailable: update.previous_unavailable,
        base: Some(update.base.unwrap_or(shown)),
        mcp: None,
        plugin_command: None,
        warnings: warnings.into_iter().chain(update.warnings).collect(),
    })
}

/// The base `request` names, read as `add` reads its input.
fn base_input(cx: &Context, request: &AddRequest) -> Result<BaseInput, OpError> {
    if let Some(source) = oci_source(cx, request)? {
        return Ok(BaseInput::Package(source));
    }
    match add_input(cx, request)? {
        AddInput::Https { .. } => Err(OpError::new(
            ErrorCode::UsageError,
            "a base is a project (a path or a Git reference) or a package (an OCI reference)",
        )),
        input => Ok(BaseInput::Project(input)),
    }
}

/// The source `input` names in `project`, with the commit a Git ref names now.
async fn base_source(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    input: BaseInput,
    warnings: &mut Vec<Issue>,
) -> Result<(Source, Option<String>), OpError> {
    Ok(match input {
        BaseInput::Package(source) => (source, None),
        BaseInput::Project(AddInput::Local { path }) => {
            // The project's own directory as its base is a cycle, refused before it is written.
            let path = relative_to(project.dir(), &path);
            (Source::Local { path }, None)
        }
        BaseInput::Project(AddInput::Git { url, path, git_ref }) => {
            let resolved =
                resolve_git_ref(cx, net, &url, path.as_deref(), git_ref.as_ref()).await?;
            warnings.extend(resolved.shadowed_tag.as_deref().map(shadowed_tag_warning));
            let (git_ref, path, commit) = (resolved.git_ref, resolved.path, resolved.commit);
            (Source::Git { url, path, git_ref }, Some(commit.to_string()))
        }
        BaseInput::Project(AddInput::Https { .. }) => unreachable!("a download is refused above"),
    })
}

/// The report of a base that `resolve_lockfile` does not report, and for a local base the
/// tools of the skills the agent inherits from it, so the person who adds it sees what it runs and
/// pre-approves (Report every item).
fn unreported(
    source: &Source,
    report: &BaseReport,
    obtained: &ObtainedAgent,
) -> (BaseReportDocument, Vec<SkillTools>) {
    let pin = (&obtained.digest, obtained.revision.as_deref());
    if source.is_external() {
        return (base_document(source, report, pin.0, pin.1), Vec::new());
    }
    // A local base has no previous pin: everything it brings is new.
    base_update(
        source,
        report,
        pin,
        &obtained.package,
        None,
        None,
        &mut Vec::new(),
    )
}

/// `[base]` as the document lists it: added when the definition had none, updated when its
/// source or its pinned package changed, and unchanged otherwise.
fn table_change(
    project: &Project,
    source: &Source,
    obtained: &ObtainedAgent,
) -> (
    Vec<ComponentChange>,
    Vec<ComponentUpdate>,
    Vec<ComponentChange>,
) {
    let change = || ComponentChange {
        component: ComponentKind::Base,
        name: None,
        index: None,
        source: source.shown(),
        revision: obtained.revision.clone(),
        version: None,
        digest: Some(obtained.digest),
        hook: None,
    };
    let Some(existing) = project.definition().base() else {
        return (vec![change()], Vec::new(), Vec::new());
    };
    let previous = project
        .lockfile()
        .and_then(|lockfile| lockfile.base.as_ref())
        .filter(|previous| previous.source == existing.source);
    if existing.source == *source
        && previous.is_none_or(|previous| previous.digest == obtained.digest)
    {
        return (Vec::new(), Vec::new(), vec![change()]);
    }
    let update = ComponentUpdate {
        component: ComponentKind::Base,
        name: None,
        index: None,
        source: source.shown(),
        old_source: existing.source.shown(),
        old_ref: git_ref_text(&existing.source),
        new_ref: git_ref_text(source),
        old_version: None,
        new_version: None,
        old_method: None,
        new_method: None,
        old_revision: previous.and_then(|previous| previous.revision.clone()),
        new_revision: obtained.revision.clone(),
        old_digest: previous.map(|previous| previous.digest),
        // `pandra.lock` pins no `path` base's package.
        new_digest: source.is_external().then_some(obtained.digest),
        hook: None,
    };
    (Vec::new(), vec![update], Vec::new())
}

/// The source a `--base` argument names when it is an OCI reference; `None` for every input that
/// `add_input` reads.
///
/// # Errors
///
/// `reference_without_tag` for an OCI reference with neither a tag nor a digest.
pub(crate) fn oci_source(cx: &Context, request: &AddRequest) -> Result<Option<Source>, OpError> {
    let AddSource::Input {
        text, path: None, ..
    } = &request.source
    else {
        return Ok(None);
    };
    // `parse_add_input` takes an existing local path first.
    if cx.current_dir().join(text).symlink_metadata().is_ok() {
        return Ok(None);
    }
    match Reference::parse(text) {
        Ok(Reference::Oci(reference)) if reference.is_pinned() => Ok(Some(Source::Oci {
            written: text.clone(),
            reference,
        })),
        Ok(Reference::Oci(_)) => Err(without_tag(text)),
        _ => Ok(None),
    }
}
