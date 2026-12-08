//! The `init` and `build` operations: creating a project and building its package into a file or
//! into the store.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_fs::{Budget, FsError, LockDir, NamedLock, create_new, write_atomic};
use pandra_package::{
    AgentName, Digest, Escaped, Limits, OciArtifact, Package, ServerName, Untrusted,
    write_package_file,
};
use pandra_project::{
    BuildInputs, BuildWarning, Confinement, DEFINITION_FILE, ExternalContent,
    INSTRUCTIONS_PLACEHOLDER, LockMode, Project, ProjectError, SourceInput, derive_name,
    init_template,
};
use pandra_protocol::{
    BaseReportDocument, BuildDocument, CommandLine, ErrorCode, Event, InitDocument, InitResult,
    Issue, LocalName, NameSource, PackageResult, Phase, SCHEMA_VERSION,
};
use pandra_state::{NameChoice, NameOrigin};

use crate::agents::{BuildChain, LocalAgents, base_document};
use crate::build_scope::BuildScope;
use crate::error::{require_utf8, warning_issue};
use crate::harness::RESERVED_ENV;
use crate::lock::{Prepinned, check_fresh, update_lockfile};
use crate::net::{LOCKS_DIR, Net};
use crate::sources::materialize;
use crate::store::store_under_name;
use crate::{Context, OpError, Remediation};

/// The permissions of every file these operations create; the process's umask can remove bits.
pub(crate) const FILE_MODE: u32 = 0o644;

/// The file `init` creates for the first instructions entry.
const INSTRUCTIONS_FILE: &str = "instructions.md";

/// What `init` is asked for.
#[derive(Debug, Clone, Default)]
pub struct InitRequest {
    /// The agent name from `--name`; derived from the directory's name when absent.
    pub name: Option<AgentName>,
}

/// Creates `pandra.toml` and, when it is absent, `instructions.md` in the current directory.
///
/// # Errors
///
/// `project_exists` when `pandra.toml` exists (nothing is written), `name_required` when no name
/// is given and none can be derived from the directory, and `io_error` for any other failure.
pub async fn init(cx: &Context, request: InitRequest) -> Result<InitDocument, OpError> {
    let dir = cx.current_dir();
    let definition = dir.join(DEFINITION_FILE);
    // Checked first so that an existing project is reported as such even when no name can be
    // derived; `create_new` below still decides atomically.
    if definition.symlink_metadata().is_ok() {
        return Err(project_exists(&definition));
    }
    let (name, name_source) = if let Some(name) = request.name {
        (name, NameSource::Flag)
    } else {
        let derived = dir.file_name().and_then(derive_name).ok_or_else(|| {
            OpError::new(
                ErrorCode::NameRequired,
                "no agent name can be derived from the directory name",
            )
            .with_remediation(Remediation {
                command: CommandLine::new(["pandra", "init", "--name", "NAME"]),
                needs_user: false,
                description: "choose the agent name".to_owned(),
            })
        })?;
        (derived, NameSource::Directory)
    };
    cx.cancel().check()?;

    match create_new(&definition, init_template(&name).as_bytes(), FILE_MODE) {
        Ok(()) => {}
        Err(FsError::Exists { path }) => return Err(project_exists(&path)),
        Err(error) => return Err(error.into()),
    }
    let mut created = vec![DEFINITION_FILE.to_owned()];
    match create_new(
        &dir.join(INSTRUCTIONS_FILE),
        INSTRUCTIONS_PLACEHOLDER.as_bytes(),
        FILE_MODE,
    ) {
        Ok(()) => created.push(INSTRUCTIONS_FILE.to_owned()),
        // An existing file is the user's, and is never overwritten.
        Err(FsError::Exists { .. }) => {}
        Err(error) => return Err(error.into()),
    }

    Ok(InitDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        project: InitResult {
            dir: dir.to_string_lossy().into_owned(),
            name: name.as_str().to_owned(),
            name_source,
            created,
        },
        warnings: Vec::new(),
    })
}

/// The failure of `init` in a directory that has a definition already.
fn project_exists(path: &Path) -> OpError {
    OpError::new(
        ErrorCode::ProjectExists,
        format!("{} already exists", Escaped(path.display())),
    )
}

/// Whether a build may change `pandra.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockfileMode {
    /// The lockfile is read as it is; a stale one fails the build.
    Frozen,
    /// The lockfile is brought up to date first (`--lock-update`).
    Update,
}

/// A package built from a project directory.
#[derive(Debug, Clone)]
pub struct BuiltProject {
    /// The canonical project directory.
    pub project_dir: PathBuf,
    /// The package.
    pub package: Package,
    /// The package as an OCI artifact, whose digest identifies it.
    pub artifact: OciArtifact,
    /// The problems that did not stop the build, for the caller to report.
    pub warnings: Vec<Issue>,
    /// Why the package records no source repository, which only `push` reports: a warning about
    /// uncommitted files on every build is out of place, and Cargo checks the VCS state only when
    /// it publishes. `None` in a package a scope kept, which only `guild sync` and a quest's
    /// checks take.
    pub provenance_omitted: Option<Issue>,
    /// The local files the package was built from.
    pub packaged: Vec<PathBuf>,
    /// What the base contributes, when the project has one; `agent inspect` shows it. `None` in a
    /// package a scope kept, which only `guild sync` and a quest's checks take.
    pub base: Option<BaseReportDocument>,
    /// The entries and bytes read from the project's own directory, external content not
    /// counted; a base built as part of a chain charges them to the operation's budget. `(0, 0)`
    /// in a package a scope kept, whose reads were charged when it was built.
    pub(crate) local_read: (usize, u64),
}

/// Opens the project in `dir`, with `pandra init` as the remedy when the current directory has no
/// `pandra.toml`. Another directory gets no step: `pandra init` acts on the current directory.
pub(crate) fn open_project(cx: &Context, dir: &Path) -> Result<Project, OpError> {
    Project::open(dir, &RESERVED_ENV).map_err(|error| {
        let here =
            matches!(&error, ProjectError::NotFound { dir } if *dir == cx.canonical_current_dir());
        let error = OpError::from(error);
        if here {
            error.with_remediation(Remediation {
                command: CommandLine::new(["pandra", "init"]),
                needs_user: false,
                description: "create an agent project in the current directory".to_owned(),
            })
        } else {
            error
        }
    })
}

/// Takes the lock of the project in `dir`, which `add`, `remove`, `lock`, and `--lock-update`
/// hold from reading `pandra.toml` to their last write, and opens the project under it.
///
/// # Errors
///
/// The errors of [`open_project`] before anything is written when `dir` has no regular
/// `pandra.toml`, such as `project_not_found`; the errors of taking the lock; and the other errors
/// of [`open_project`], such as a `pandra.toml` that does not parse, under the lock, once its file
/// is made.
pub(crate) async fn lock_project(
    cx: &Context,
    dir: &Path,
) -> Result<(NamedLock, Project), OpError> {
    // A directory without a definition is refused before the lock's file is made, through the
    // error `open_project` gives, which reads no file then; the project is read once, under the
    // lock.
    if !dir.join(DEFINITION_FILE).is_file() {
        open_project(cx, dir)?;
    }
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    let key = Digest::sha256(canonical.as_os_str().as_encoded_bytes()).hex();
    let mut locks = LockDir::open(&cx.dirs().data_dir().join(LOCKS_DIR))?;
    let lock = locks.named(&format!("project-{key}"), || {}).await?;
    Ok((lock, open_project(cx, dir)?))
}

/// The description of a step whose command acts on the project in `dir`, a canonical directory:
/// `description` as it is in the current directory, and otherwise naming where to run it.
pub(crate) fn step_in(cx: &Context, dir: &Path, description: &str) -> String {
    if dir == cx.canonical_current_dir() {
        description.to_owned()
    } else {
        format!("{description}, run in {}", Escaped(dir.display()))
    }
}

/// Builds the project in `dir`: the build behind every command that takes a local project.
///
/// With [`LockfileMode::Update`], the lockfile is first brought up to date as `pandra lock`
/// does, under the project's lock; with [`LockfileMode::Frozen`], a missing or stale lockfile
/// fails. The content of external sources comes from the source store, or is fetched by its
/// pin and verified.
///
/// # Errors
///
/// `project_not_found` (with `pandra init` as the remedy in the current directory) when `dir` has
/// no `pandra.toml`, `lockfile_missing` or `lockfile_stale` (with `pandra lock` as the remedy, run
/// in `dir`), the errors of updating the lockfile and fetching sources, and the errors of reading
/// and building the project.
pub async fn build_project(
    cx: &Context,
    dir: &Path,
    lockfile: LockfileMode,
) -> Result<BuiltProject, OpError> {
    Box::pin(build_chained(
        cx,
        dir,
        lockfile,
        SourceInput::Discover,
        None,
        &BuildChain::default(),
        &mut cx.read_budget(),
    ))
    .await
}

/// Builds the project in `dir` as [`build_project`] does, as part of `chain`, with its local paths
/// confined as `confinement` says when it is a project of a fetched repository, and its reads
/// of sources charged to `budget`, the operation's one source-reading budget, which every base
/// of the chain shares.
///
/// # Errors
///
/// As [`build_project`], and `base_cycle` when `dir` is in `chain` already.
pub(crate) async fn build_chained(
    cx: &Context,
    dir: &Path,
    lockfile: LockfileMode,
    source: SourceInput<'_>,
    confinement: Option<&Confinement>,
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<BuiltProject, OpError> {
    // Boxed: the fetch's future holds the definition, which would make this one large.
    let fetched = Box::pin(fetch_sources(
        cx,
        dir,
        lockfile,
        confinement,
        chain,
        LocalAgents::Build,
        budget,
    ))
    .await?;
    build_fetched(cx, fetched, source)
}

/// The second half of a build: the package of `fetched`, whose sources were fetched with
/// [`fetch_sources`].
///
/// # Errors
///
/// The errors of building the project.
pub(crate) fn build_fetched(
    cx: &Context,
    fetched: FetchedProject,
    source: SourceInput<'_>,
) -> Result<BuiltProject, OpError> {
    // A project of a fetched repository is a checkout of its own each time, and a given provenance
    // comes from the caller: only an unconfined project's build with its own is kept.
    let keeps = fetched.project.confinement().is_none() && matches!(source, SourceInput::Discover);
    if keeps && let Some(mut built) = fetched.builds.built(fetched.project.dir()) {
        // The warnings of this use's own fetch, then those the kept build gave.
        let mut warnings = fetched.warnings;
        warnings.append(&mut built.warnings);
        built.warnings = warnings;
        return Ok(built);
    }
    // The phase starts once the sources are fetched and the base is built, each with phases of
    // its own: a phase ends when the next one starts, so starting it earlier would show the agent
    // built before its base.
    let definition = fetched.project.definition();
    let subject = match definition.version() {
        Some(version) => format!("{} {version}", definition.name()),
        None => definition.name().to_string(),
    };
    cx.emit(Event::Progress {
        phase: Phase::Building,
        subject: Some(subject),
    });
    let built = fetched.builds.build(|repositories| {
        pandra_project::build(
            &fetched.project,
            &BuildInputs {
                repositories,
                external: &fetched.external,
                limits: Limits::default(),
                source,
            },
        )
    })?;
    refuse_reserved_servers(built.package.manifest().mcp_servers.keys())?;
    cx.cancel().check()?;
    let definition = fetched.project.definition();
    let base = definition
        .base()
        .zip(built.base.as_ref())
        .zip(fetched.external.base_digest())
        .map(|((entry, report), digest)| {
            let revision = fetched
                .project
                .lockfile()
                .and_then(|lockfile| lockfile.base.as_ref())
                .and_then(|locked| locked.revision.as_deref());
            base_document(&entry.source, report, &digest, revision)
        });

    let mut build_warnings = Vec::new();
    let mut provenance_omitted = None;
    for warning in &built.warnings {
        let issue = warning_issue(warning);
        match warning {
            BuildWarning::ProvenanceOmitted { .. } => provenance_omitted = Some(issue),
            BuildWarning::LicenseFileSkipped { .. } => build_warnings.push(issue),
        }
    }
    let mut warnings = fetched.warnings;
    warnings.extend(build_warnings.iter().cloned());
    let built = BuiltProject {
        project_dir: fetched.project.dir().to_owned(),
        package: built.package,
        artifact: built.artifact,
        warnings,
        provenance_omitted,
        packaged: built.packaged,
        local_read: (built.local_entries, built.local_bytes),
        base,
    };
    if keeps {
        fetched.builds.keep(&built, &build_warnings);
    }
    Ok(built)
}

/// Refuses MCP servers named `names` when one takes a name reserved for Pandra's answer tool:
/// a built package's servers, its base's included, before the build is kept or written, and a
/// definition's own before its lockfile is updated.
///
/// # Errors
///
/// `mcp_server_name_reserved`, naming each such server.
fn refuse_reserved_servers<'a>(
    names: impl IntoIterator<Item = &'a ServerName>,
) -> Result<(), OpError> {
    let reserved: Vec<String> = names
        .into_iter()
        .filter(|name| name.is_reserved())
        .map(|name| format!("`{}`", Untrusted(name.as_str())))
        .collect();
    if reserved.is_empty() {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::McpServerNameReserved,
        format!(
            "the MCP server names {} are reserved for Pandra's answer tool: a name may not start with `pandra-answer` or `pandra_answer`",
            reserved.join(", ")
        ),
    ))
}

/// A project whose lockfile is fresh, with the content of every locked source.
pub(crate) struct FetchedProject {
    /// The project.
    pub(crate) project: Project,
    /// The content of its external sources.
    pub(crate) external: ExternalContent,
    /// The problems fetching found that did not stop it.
    pub(crate) warnings: Vec<Issue>,
    /// The scope of the context the sources were fetched in, which the build shares.
    pub(crate) builds: Arc<BuildScope>,
    /// The project's lock, held while the lockfile was updated and until the build is done.
    _lock: Option<NamedLock>,
}

/// The first half of a build: the lockfile checked, or brought up to date with
/// [`LockfileMode::Update`], and every locked source materialized, which `sync
/// --no-install-project` stops after, with a base given by `path` built only with
/// [`LocalAgents::Build`]. `dir` is entered into `chain`, and its local paths are confined as
/// `confinement` says.
///
/// # Errors
///
/// As [`build_project`], without the errors of building, and `base_cycle` when `dir` is in
/// `chain` already.
pub(crate) async fn fetch_sources(
    cx: &Context,
    dir: &Path,
    lockfile: LockfileMode,
    confinement: Option<&Confinement>,
    chain: &BuildChain,
    local_agents: LocalAgents,
    budget: &mut Budget,
) -> Result<FetchedProject, OpError> {
    // A project and every base of its chain share one scope, unless the caller opened one for
    // more builds.
    let cx = &cx.sharing_builds();
    let builds = Arc::clone(cx.builds().expect("a context sharing builds has a scope"));
    cx.cancel().check()?;
    let dir = match fs::canonicalize(dir) {
        Ok(dir) => dir,
        Err(error) => {
            // The error opening it gives, such as `project_not_found`.
            open_project(cx, dir)?;
            return Err(OpError::new(
                ErrorCode::IoError,
                format!(
                    "cannot read {}: {error}",
                    pandra_package::Escaped(dir.display())
                ),
            ));
        }
    };
    let dir = dir.as_path();
    let chain = chain.entering(dir)?;
    let net = Net::new(cx);
    let lock = match lockfile {
        LockfileMode::Update => {
            let (lock, project) = lock_project(cx, dir).await?;
            // A build refuses the definition's own servers before the update writes the
            // lockfile, and a base's once the package is built; a fetch of the dependencies
            // alone builds nothing, so it refuses none.
            if local_agents == LocalAgents::Build {
                let servers = project.definition().mcp_servers();
                refuse_reserved_servers(servers.iter().map(|entry| &entry.server.name))?;
            }
            // Lock resolution charges a budget of its own, so its builds stay out of this scope.
            let update = update_lockfile(
                &cx.for_lock_resolution(),
                &net,
                &project,
                &LockMode::Sync,
                Prepinned::new(cx),
            )
            .await?;
            // The written lockfile changes what `git status` shows, and a package built before it
            // may have been built from the old one.
            if update.changes.written {
                builds.clear();
            }
            Some(lock)
        }
        LockfileMode::Frozen => None,
    };
    let project = match confinement {
        // A project of a fetched repository reads nothing outside the fetched files.
        Some(confinement) => open_project(cx, dir)?.confined_to(confinement),
        None => open_project(cx, dir)?,
    };
    check_fresh(cx, &project)?;
    let (external, warnings) =
        materialize(cx, &net, &project, &chain, local_agents, budget).await?;
    cx.cancel().check()?;
    Ok(FetchedProject {
        project,
        external,
        warnings,
        builds,
        _lock: lock,
    })
}

/// Where `build` puts the package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildOutput {
    /// A package file; a relative path is relative to the current directory.
    File(PathBuf),
    /// The store, under a local name.
    Store {
        /// The name from `--name`; the manifest `name` when absent, which is taken only when it is
        /// free or names a package built from the same project directory.
        name: Option<LocalName>,
    },
}

/// What `build` is asked for.
#[derive(Debug, Clone)]
pub struct BuildRequest {
    /// The project directory; a relative path is relative to the current directory, and `None` is
    /// the current directory.
    pub project: Option<PathBuf>,
    /// Where the package goes.
    pub output: BuildOutput,
    /// Whether the lockfile may change.
    pub lockfile: LockfileMode,
}

/// Builds the project in `request.project`, or in the current directory when it is `None`, into a
/// package file, replacing an existing file atomically, or into the store under a local name,
/// recording the canonical project directory as the name's origin. A file named relatively is
/// written relative to the current directory. A failed build leaves the file or the store as it
/// was.
///
/// # Errors
///
/// The errors of [`build_project`], `io_error` when the file cannot be written, and for the store,
/// `name_in_use` with the commands that pass `--name` when the name is refused,
/// `configuration_not_found` when the configuration file that was named does not exist, and the
/// errors of the store.
pub async fn build(cx: &Context, request: BuildRequest) -> Result<BuildDocument, OpError> {
    let dir = match &request.project {
        Some(path) => cx.current_dir().join(path),
        None => cx.current_dir().to_path_buf(),
    };
    let built = build_project(cx, &dir, request.lockfile).await?;
    let manifest = built.package.manifest();
    let mut warnings = built.warnings;
    let package = match request.output {
        BuildOutput::File(output) => {
            let file = cx.current_dir().join(output);
            let bytes = write_package_file(&built.artifact, None)?;
            write_atomic(&file, &bytes, FILE_MODE)?;
            PackageResult {
                package_digest: built.artifact.digest(),
                name: manifest.name.as_str().to_owned(),
                version: manifest.version.clone(),
                file: Some(file.to_string_lossy().into_owned()),
                local_name: None,
                previous_digest: None,
                previous_deleted: false,
                unchanged: false,
                previous_name: None,
                settings: Vec::new(),
                secrets: Vec::new(),
            }
        }
        BuildOutput::Store { name } => {
            let choice = match name {
                Some(name) => NameChoice::Explicit(name),
                None => NameChoice::FromManifest(manifest.name.clone().into()),
            };
            let project_dir = require_utf8(&built.project_dir)?;
            // A build of another directory repeats it, canonical, so the step runs from anywhere.
            let command: &[&str] = match request.project {
                Some(_) => &["build", project_dir],
                None => &["build"],
            };
            let origin = NameOrigin::Build {
                project_dir: project_dir.to_owned(),
            };
            let named = store_under_name(cx, &built.package, choice, origin, command).await?;
            let (package, store_warnings) = named.into_result(manifest);
            warnings.extend(store_warnings);
            package
        }
    };
    Ok(BuildDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        package,
        warnings,
    })
}
