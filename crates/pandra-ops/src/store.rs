//! Putting packages into the store under a local name, as `build` into the store and `agent load`
//! do, and reading package files from anywhere.
//!
//! The package is written to a temporary directory first, without a lock. Then, holding the
//! configuration lock and the store-wide lock in that order, the configuration is read, the name is
//! decided without writing anything, the package is published, and the name is bound; a package
//! published for a binding that then fails is released at once. The files of packages released
//! meanwhile are deleted after both locks are dropped.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use pandra_config::{ConfigRead, ProblemKind};

use crate::config::load::load_lenient;
use crate::remedy::pandra_command;
use pandra_fs::{ConfigLock, FsError, LockDir, StoreLock, error_chain};
use pandra_package::{
    AgentName, Digest, Escaped, Limits, Manifest, Package, PackageFile, ShownCommand,
    max_package_file_bytes, read_package_file,
};
use pandra_protocol::{
    ErrorCode, Event, Identity, Issue, IssueCode, LoadDocument, LocalName, LockKind, PackageResult,
    SCHEMA_VERSION, Timestamp, command_reference,
};
use pandra_state::{
    BindOutcome, BindRequest, ConfigUse, LocalNames, NameChoice, NameOrigin, OlderKind,
    PackageUsers, PendingRemoval, ReferenceRecord, Release, SessionPackageUsers, Store, StoreError,
};
use rustix::fs::{Mode, OFlags};
use serde_json::json;

use crate::agent::listed_secret_names;
use crate::error::require_utf8;
use crate::resolve::shared_names;
use crate::{Context, OpError, Remediation};

/// The Pandra that binds a name, as the store records it.
const BUILDER: &str = concat!("pandra ", env!("CARGO_PKG_VERSION"));

/// The placeholder for another name in the remediation of a name in use.
const OTHER_NAME: &str = "OTHER";

/// Who uses stored packages besides their identities: the sessions whose records name them.
/// Every change to the store passes it, so that a package sessions use is never deleted.
pub fn package_users(cx: &Context) -> Box<dyn PackageUsers> {
    Box::new(SessionPackageUsers::new(cx.dirs()))
}

/// The warning that the package with `digest` stays in the store because releasing it failed
/// with `error`, with the error's steps in `details.remediation`, as a warning shows them.
pub(crate) fn package_kept(digest: &Digest, error: StoreError) -> Issue {
    let error = OpError::from(error);
    let mut details = json!({ "package_digest": digest });
    // The store record that kept it, by which a prune that warns about the record leaves it out.
    if let Some(record) = error.details().and_then(|details| details.get("record")) {
        details["record"] = record.clone();
    }
    if !error.remediation().is_empty() {
        let steps: Vec<_> = error.remediation().iter().map(Remediation::step).collect();
        details["remediation"] = json!(steps);
    }
    Issue {
        code: IssueCode::PackageKept,
        message: format!(
            "{digest} stays in the store because it cannot be released now: {}",
            error.message()
        ),
        details: Some(details),
    }
}

/// The `record_invalid` warning of a store record this Pandra cannot use, with the error's message,
/// its `details.record`, and its steps in `details.remediation`, as a warning shows them.
pub(crate) fn record_warning(error: StoreError) -> Issue {
    record_issue(&OpError::from(error))
}

/// The `record_invalid` issue of `error`, a store record's, with its message, its
/// `details.record`, and its steps in `details.remediation`.
pub(crate) fn record_issue(error: &OpError) -> Issue {
    let mut details = error.details().cloned().unwrap_or_else(|| json!({}));
    if !error.remediation().is_empty() {
        let steps: Vec<_> = error.remediation().iter().map(Remediation::step).collect();
        details["remediation"] = json!(steps);
    }
    Issue {
        code: IssueCode::RecordInvalid,
        message: error.message().to_owned(),
        details: Some(details),
    }
}

/// The store records a command goes on without, gathered as it reads them.
#[derive(Default)]
pub(crate) struct UnusableRecords {
    /// The warnings of records that are not of an older form, each with its own step.
    others: Vec<Issue>,
    /// The warnings of records of an older form, without steps.
    older: Vec<Issue>,
    /// The local names whose entries are of an older form.
    names: Vec<LocalName>,
    /// The remote identities whose records are of an older form.
    identities: Vec<Identity>,
}

impl UnusableRecords {
    /// Keeps the warning of `error` when it is about a store record this Pandra cannot use.
    ///
    /// # Errors
    ///
    /// `error` itself for any other error, such as one of reading the data directory.
    pub(crate) fn note(&mut self, error: StoreError) -> Result<(), StoreError> {
        if !error.is_unusable_record() {
            return Err(error);
        }
        let kind = match &error {
            StoreError::OlderForm(older) => Some(older.kind.clone()),
            _ => None,
        };
        match kind {
            Some(OlderKind::Names(names)) => self.names.extend(names),
            Some(OlderKind::Reference(identity)) => self.identities.push(identity),
            // No listing reads approvals; one keeps its own step, as any other record does.
            Some(OlderKind::Approval(_)) | None => {
                self.others.push(record_warning(error));
                return Ok(());
            }
        }
        let mut warning = record_warning(error);
        if let Some(details) = warning
            .details
            .as_mut()
            .and_then(|details| details.as_object_mut())
        {
            details.remove("remediation");
        }
        self.older.push(warning);
        Ok(())
    }

    /// The warnings, those of records of an older form last, the last of them with the one step
    /// that removes them all.
    pub(crate) fn warnings(self, cx: &Context) -> Vec<Issue> {
        let Self {
            mut others,
            mut older,
            names,
            identities,
        } = self;
        if let Some(last) = older.last_mut() {
            let description = match (names.is_empty(), identities.is_empty()) {
                (false, true) => "remove the local names whose entries this version cannot use",
                (true, false) => "remove the remote agents whose records this version cannot use",
                _ => {
                    "remove the local names and remote agents whose records this version cannot use"
                }
            };
            let mut args = vec![
                "agent".to_owned(),
                "remove".to_owned(),
                "--force".to_owned(),
            ];
            args.extend(names.iter().map(ToString::to_string));
            args.extend(identities.iter().map(command_reference));
            let step = Remediation {
                command: pandra_command(cx, args),
                // It removes what the user did not name.
                needs_user: true,
                description: description.to_owned(),
            };
            if let Some(details) = last.details.as_mut() {
                details["remediation"] = json!([step.step()]);
            }
        }
        others.append(&mut older);
        others
    }
}

/// The local names and the remote identities' records of `store` that this Pandra can use, read
/// for reading only, with the records it cannot use noted.
///
/// # Errors
///
/// The errors of reading the records other than a record this Pandra cannot use, such as `Io`.
pub(crate) fn usable_records(
    store: &Store,
) -> Result<(LocalNames, Vec<ReferenceRecord>, UnusableRecords), StoreError> {
    let mut unusable = UnusableRecords::default();
    let names = match store.names() {
        Ok(names) => names,
        Err(error) => {
            unusable.note(error)?;
            LocalNames::default()
        }
    };
    let references = store.scan_reference_records()?;
    for error in references.unusable {
        unusable.note(error)?;
    }
    Ok((names, references.usable, unusable))
}

/// The warnings of the store records this Pandra cannot use, as `agent list` gives them: one per
/// record, those of an older form last with one step that removes them all.
///
/// # Errors
///
/// As [`usable_records`].
pub(crate) fn unusable_store_records(cx: &Context) -> Result<Vec<Issue>, OpError> {
    let (_, _, unusable) = usable_records(&Store::read_only(cx.dirs()))?;
    Ok(unusable.warnings(cx))
}

/// The [`package_kept`] warning when `release` kept the package with `digest` because a session
/// record cannot be used.
pub(crate) fn kept_for_record(digest: &Digest, release: &Release) -> Option<Issue> {
    let Release::KeptForUnusableRecord(record) = release else {
        return None;
    };
    Some(package_kept(
        digest,
        StoreError::SessionsUnreadable(record.clone()),
    ))
}

/// The pins of `lockfile` that its rewrite drops: each whose identity and digest `keep`, what the
/// new lockfile names, lacks. [`StalePins::scan`] reads the records before the command writes
/// anything, so a record that cannot be read refuses the command before it changes a file, and
/// the store is opened and locked only when such a pin exists.
pub(crate) struct StalePins {
    lockfile: PathBuf,
    keep: HashSet<(Identity, Digest)>,
    any: bool,
}

impl StalePins {
    /// Reads every pin of `lockfile` from the records, without creating the store.
    ///
    /// # Errors
    ///
    /// The errors of reading the records.
    pub(crate) fn scan(
        cx: &Context,
        lockfile: PathBuf,
        keep: HashSet<(Identity, Digest)>,
    ) -> Result<Self, OpError> {
        let any = Store::read_only(cx.dirs())
            .lockfile_pins()?
            .remove(&lockfile)
            .unwrap_or_default()
            .into_iter()
            .any(|(identity, pin)| !keep.contains(&(identity, pin.digest)));
        Ok(Self {
            lockfile,
            keep,
            any,
        })
    }

    /// Drops the pins, once the lockfile is written, under the store-wide lock it takes, and
    /// releases their packages. Returns the [`kept_for_record`] warning of each package a session
    /// record that cannot be used keeps.
    ///
    /// # Errors
    ///
    /// The errors of reading and writing the records and of releasing the packages.
    pub(crate) async fn drop(self, cx: &Context) -> Result<Vec<Issue>, OpError> {
        if !self.any {
            return Ok(Vec::new());
        }
        let store = Store::open(cx.dirs())?;
        let locks = store.lock_dir()?;
        let lock = lock_store(cx, &locks).await?;
        let (pending, warnings) = self.drop_locked(cx, &store, &lock)?;
        drop(lock);
        for pending in pending {
            finish(Some(pending));
        }
        Ok(warnings)
    }

    /// Drops the pins under the store-wide `lock` the caller holds. Returns the removals to finish
    /// once the lock is released, and the warnings of [`StalePins::drop`].
    ///
    /// # Errors
    ///
    /// The errors of [`StalePins::drop`].
    pub(crate) fn drop_locked(
        self,
        cx: &Context,
        store: &Store,
        lock: &StoreLock<'_>,
    ) -> Result<(Vec<PendingRemoval>, Vec<Issue>), OpError> {
        if !self.any {
            return Ok((Vec::new(), Vec::new()));
        }
        let (released, pending) =
            store.unpin_except(lock, &self.lockfile, &self.keep, &*package_users(cx))?;
        let mut warnings = Vec::new();
        for (_, digest, release) in released {
            warnings.extend(kept_for_record(&digest, &release?));
        }
        Ok((pending, warnings))
    }
}

/// What `agent load` is asked for.
#[derive(Debug, Clone)]
pub struct LoadRequest {
    /// The package file; a relative path is relative to the current directory.
    pub file: PathBuf,
    /// The local name from `--name`; the manifest `name` when absent.
    pub name: Option<LocalName>,
}

/// Reads a package file into the store under a local name, as `agent load` does.
///
/// The file is read from anywhere, so it is untrusted: its size is checked before it is read,
/// and it is verified completely before anything is stored. The name records the file's canonical
/// path as its origin; unlike a build, a load never moves a name that another load or a build
/// holds without `--name`.
///
/// # Errors
///
/// `package_file_invalid` for a file that is not a valid package file, `path_invalid` for a path
/// that is not UTF-8, `io_error` for a file that cannot be read, and the errors of storing it
/// under a name.
pub async fn agent_load(cx: &Context, request: LoadRequest) -> Result<LoadDocument, OpError> {
    let path = cx.current_dir().join(&request.file);
    let file = fs::canonicalize(&path).map_err(|source| FsError::Io {
        operation: "find the package file",
        path,
        source,
    })?;
    let file_text = require_utf8(&file)?.to_owned();
    let read = read_package_file_bounded(&file)?;
    let manifest = read.package.manifest();
    let choice = match request.name {
        Some(name) => NameChoice::Explicit(name),
        None => NameChoice::FromManifest(manifest.name.clone().into()),
    };
    let origin = NameOrigin::Load {
        file: file_text.clone(),
    };
    let command = ["agent", "load", file_text.as_str()];
    let named = store_under_name(cx, &read.package, choice, origin, &command).await?;
    let (package, warnings) = named.into_result(manifest);
    Ok(LoadDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        package,
        warnings,
    })
}

/// Reads and verifies the package file at `path`, which may come from anywhere: it is opened
/// once, without waiting on a FIFO, the opened file's type is checked, a size larger than a
/// package file can be is refused, and at most that bound and one more byte are read from it. The
/// extra byte tells a file that grew past the bound after its size was read, which is refused too.
///
/// # Errors
///
/// `package_file_invalid` for a file that is not a regular file, is larger than a package file
/// can be, or is not a valid package file, and `io_error` when it cannot be read.
pub(crate) fn read_package_file_bounded(path: &Path) -> Result<PackageFile, OpError> {
    let limits = Limits::default();
    let max = max_package_file_bytes(&limits);
    let io_error = |source| {
        OpError::from(FsError::Io {
            operation: "read the package file",
            path: path.to_path_buf(),
            source,
        })
    };
    // A link the user named is followed; the type is read from the opened file, so nothing can
    // be swapped in after the check.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(
        rustix::fs::open(path, flags, Mode::empty()).map_err(|errno| io_error(errno.into()))?,
    );
    let metadata = file.metadata().map_err(io_error)?;
    if !metadata.is_file() {
        return Err(package_file_invalid(path, "it is not a regular file"));
    }
    if metadata.len() > max {
        return Err(package_file_invalid(
            path,
            format_args!(
                "the file has {} bytes, more than the {max} a package file can have",
                metadata.len()
            ),
        ));
    }
    // The capped read tells a file that grew after its size was read.
    let Some(bytes) = pandra_fs::read_capped(file, max).map_err(io_error)? else {
        return Err(package_file_invalid(
            path,
            format_args!("the file has more than the {max} bytes a package file can have"),
        ));
    };
    read_package_file(&bytes, &limits).map_err(|error| {
        package_file_invalid(
            path,
            format_args!("not a valid package file: {}", error_chain(&error)),
        )
    })
}

fn package_file_invalid(path: &Path, reason: impl fmt::Display) -> OpError {
    OpError::new(
        ErrorCode::PackageFileInvalid,
        format!("{}: {reason}", Escaped(path.display())),
    )
}

/// A package bound to a local name, and what binding it changed.
pub(crate) struct NamedPackage {
    digest: Digest,
    name: LocalName,
    previous_digest: Option<Digest>,
    previous_deleted: bool,
    unchanged: bool,
    previous_name: Option<LocalName>,
    settings: Vec<String>,
    secrets: Vec<String>,
    warnings: Vec<Issue>,
}

impl NamedPackage {
    /// The result of the command that stored the package with `manifest`, and its warnings.
    pub(crate) fn into_result(self, manifest: &Manifest) -> (PackageResult, Vec<Issue>) {
        let result = PackageResult {
            package_digest: self.digest,
            name: manifest.name.as_str().to_owned(),
            version: manifest.version.clone(),
            file: None,
            local_name: Some(self.name.to_string()),
            previous_digest: self.previous_digest,
            previous_deleted: self.previous_deleted,
            unchanged: self.unchanged,
            previous_name: self.previous_name.map(|name| name.to_string()),
            settings: self.settings,
            secrets: self.secrets,
        };
        (result, self.warnings)
    }
}

/// Stores `package` and binds the name of `choice` to it, recording `origin`.
///
/// `command` is the command that stored it, after `pandra` and without `--name`, which the
/// remediation of a name in use repeats as [`pandra_command`] builds it, with `--name` after it.
///
/// # Errors
///
/// `configuration_not_found` when the configuration file that was named does not exist, and
/// `name_in_use` with the commands that pass `--name` when the name is refused; neither stores
/// anything. The errors of the store, after which a package published for the binding is not
/// kept.
pub(crate) async fn store_under_name(
    cx: &Context,
    package: &Package,
    choice: NameChoice,
    origin: NameOrigin,
    command: &[&str],
) -> Result<NamedPackage, OpError> {
    let store = Store::open(cx.dirs())?;
    let staged = store.stage(package)?;
    let digest = *staged.digest();
    cx.cancel().check()?;

    let mut locks = store.lock_dir()?;
    let config_lock = match cx.config_path() {
        Some(path) => Some(lock_config(cx, &mut locks, path.path()).await?),
        None => None,
    };
    let store_lock = lock_store(cx, &locks).await?;
    // Read under the configuration lock, so the name decision sees what a concurrent
    // `pandra config` command has finished writing.
    let config = load_lenient(cx)?;
    let manifest_name = package.manifest().name.clone();
    let choice = kept_name(&store, choice, &origin, &manifest_name, &digest)?;
    let name = choice.name().clone();
    let (settings, secrets) = match (&choice, &config) {
        (NameChoice::Explicit(_), ConfigRead::Read(config)) => (
            config.settings_for(name.as_str()),
            listed_secret_names(cx, name.as_str(), config)
                .iter()
                .map(ToString::to_string)
                .collect(),
        ),
        _ => (Vec::new(), Vec::new()),
    };
    let mut warnings: Vec<Issue> = unreadable_warning(&config).into_iter().collect();
    let explicit = matches!(choice, NameChoice::Explicit(_));
    let request = BindRequest {
        config: config_use(&config, &name),
        name: choice,
        digest,
        manifest_name,
        origin,
        now: Timestamp::from_system_time(cx.clock().now()),
        builder: BUILDER.to_owned(),
    };

    store
        .check_bind(&store_lock, &request)
        .map_err(|error| refused(cx, error, command, &name, &warnings))?;
    store.publish(&store_lock, staged)?;
    let users = package_users(cx);
    let (outcome, renamed, pending) = match store.bind_name(&store_lock, &request, &*users) {
        Ok(bound) => bound,
        Err(error) => {
            // A package published for this binding alone has no identity; it is released at
            // once. Best effort: the binding's error is the one to report.
            let pending = store
                .release_package(&store_lock, &digest, &*users)
                .ok()
                .and_then(|(_, pending)| pending);
            drop(store_lock);
            drop(config_lock);
            finish(pending);
            return Err(refused(cx, error, command, &name, &warnings));
        }
    };
    // The local name now wins over an installed agent with the same short name.
    let shared = if explicit {
        shared_names(
            &store.reference_records()?,
            &store.names()?,
            &Identity::LocalName(name.clone()),
            name.as_str(),
        )
    } else {
        None
    };
    drop(store_lock);
    drop(config_lock);
    for pending in pending {
        finish(Some(pending));
    }
    warnings.extend(shared);
    for renamed in &renamed {
        warnings.extend(kept_for_record(&renamed.digest, &renamed.release));
    }
    let renamed = renamed.into_iter().next();
    let previous_name = renamed
        .as_ref()
        .map(|renamed| renamed.previous_name.clone());
    // A rename to a free name gives the package the old name held, when that was another one.
    let renamed_from = renamed.filter(|renamed| renamed.digest != digest);

    let (previous_digest, previous_deleted, unchanged) = match (outcome, renamed_from) {
        (BindOutcome::Moved { previous, release }, _) => {
            warnings.extend(kept_for_record(&previous, &release));
            (Some(previous), release == Release::Deleted, false)
        }
        (_, Some(from)) => (Some(from.digest), from.release == Release::Deleted, false),
        (BindOutcome::Unchanged, None) => (None, false, true),
        (BindOutcome::Assigned | BindOutcome::OriginMoved, None) => (None, false, false),
    };
    Ok(NamedPackage {
        digest,
        name,
        previous_digest,
        previous_deleted,
        unchanged,
        previous_name,
        settings,
        secrets,
        warnings,
    })
}

/// `choice`, or the name the agent already has when the user gave none: for a build, the name of
/// its project's build whose manifest `name` is the same, and for a load, the first name of the
/// digest, so a rebuild or a reload keeps a name `--name` gave.
fn kept_name(
    store: &Store,
    choice: NameChoice,
    origin: &NameOrigin,
    manifest_name: &AgentName,
    digest: &Digest,
) -> Result<NameChoice, OpError> {
    if !matches!(choice, NameChoice::FromManifest(_)) {
        return Ok(choice);
    }
    let names = store.names()?;
    let kept = names
        .iter()
        .find(|(_, record)| match origin {
            NameOrigin::Build { .. } => {
                record.origin == *origin && record.manifest_name.as_ref() == Some(manifest_name)
            }
            NameOrigin::Load { .. } => record.digest == *digest,
        })
        .map(|(name, _)| name.clone());
    Ok(kept.map_or(choice, NameChoice::Kept))
}

/// Whether the configuration uses `name`; one that cannot be read uses every name.
fn config_use(config: &ConfigRead, name: &LocalName) -> ConfigUse {
    match config {
        ConfigRead::Unreadable(_) => ConfigUse::Unreadable,
        _ if config.uses_name(name.as_str()) => ConfigUse::Used,
        _ => ConfigUse::Unused,
    }
}

/// The warning that the configuration cannot be read, so the name decision went without it.
fn unreadable_warning(config: &ConfigRead) -> Option<Issue> {
    let ConfigRead::Unreadable(problem) = config else {
        return None;
    };
    let reason = problem_reason(&problem.kind);
    Some(Issue {
        code: IssueCode::ConfigurationUnreadable,
        message: format!(
            "{}: the configuration cannot be read ({reason}), so it counts as using every local name",
            Escaped(problem.path.display())
        ),
        details: Some(json!({ "path": problem.path.to_string_lossy() })),
    })
}

/// Why a configuration file cannot be used, in a sentence fragment.
pub(crate) fn problem_reason(kind: &ProblemKind) -> String {
    match kind {
        ProblemKind::NotRegularFile => "it is not a regular file".to_owned(),
        ProblemKind::TooLarge => "it is too large".to_owned(),
        ProblemKind::NotUtf8 => "it is not UTF-8".to_owned(),
        ProblemKind::NotToml { line } => format!("it is not TOML at line {line}"),
        ProblemKind::ByteOrderMark => "it starts with a byte order mark".to_owned(),
        ProblemKind::Invalid(issues) => format!("it breaks {} rules", issues.len()),
    }
}

/// The error of a binding the store refused; a name in use comes with the commands that pass
/// `--name`, and with why the configuration could not be read.
fn refused(
    cx: &Context,
    error: StoreError,
    command: &[&str],
    name: &LocalName,
    warnings: &[Issue],
) -> OpError {
    let in_use = matches!(error, StoreError::NameInUse { .. });
    let error = OpError::from(error);
    if !in_use {
        return error;
    }
    let with_name =
        |value: &str| pandra_command(cx, command.iter().copied().chain(["--name", value]));
    // Another name is another way to the same fix, so the message names it: a step after the
    // move would store the package twice.
    let message = format!(
        "{}; to keep it, store the package under another name with `{}`",
        error.message(),
        ShownCommand(with_name(OTHER_NAME).render())
    );
    error
        .with_message(message)
        .with_issues(warnings.iter().cloned())
        .with_remediation(Remediation {
            command: with_name(name.as_str()),
            needs_user: false,
            description: format!(
                "store the package as {name}, moving the name if it names another package"
            ),
        })
}

/// Deletes the files of a package renamed out of the store, once no lock is held. What a failure
/// leaves in `tmp/` is no longer part of the store and is collected by `pandra system prune`, so
/// it is not reported.
pub(crate) fn finish(pending: Option<PendingRemoval>) {
    if let Some(pending) = pending {
        let _ = pending.finish();
    }
}

/// Takes the store-wide lock, reporting a wait for it.
pub(crate) async fn lock_store<'a>(
    cx: &Context,
    locks: &'a LockDir,
) -> Result<StoreLock<'a>, OpError> {
    Ok(locks
        .store(|| {
            cx.emit(Event::LockWait {
                lock: LockKind::Store,
            });
        })
        .await?)
}

/// Takes the lock of the configuration file at `path`, reporting a wait for it.
pub(crate) async fn lock_config(
    cx: &Context,
    locks: &mut LockDir,
    path: &Path,
) -> Result<ConfigLock, OpError> {
    Ok(locks
        .configuration(path, || {
            cx.emit(Event::LockWait {
                lock: LockKind::Configuration,
            });
        })
        .await?)
}
