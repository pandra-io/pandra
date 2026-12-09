//! The models a new target may choose: listed by the harness, the program a run would start asked
//! in an empty folder of its own, once per harness in a walk of questions.

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use pandra_backend::{BackendError, CaptureSpec, ExitStatus, Until, capture_until};
use pandra_config::{ConfigPath, Configuration, RunInputs, resolve_run};
use pandra_fs::{CancelToken, Cancelled};
use pandra_harness::{Adapter, HarnessModel, ModelList, ModelQuery};
use pandra_package::Untrusted;
use pandra_protocol::{Event, HarnessKind, Phase, RunId};
use tokio::sync::oneshot;

use crate::config::load::load;
use crate::harness::registry::harness_rules;
use crate::harness::{adapter_for, configured_selection};
use crate::run::installation::{InstallConsent, downloads_of, plan_harness};
use crate::run::{PreflightMode, harness_env};
use crate::{Context, OpError};

/// How long a harness has to list its models.
const MODELS_WAIT: Duration = Duration::from_secs(15);

/// The most bytes of a harness's output a listing reads.
const MAX_MODELS_ANSWER: usize = 256 * 1024;

/// The folder under the cache that holds each listing's own folder.
const LISTS_DIR: &str = "model-lists";

/// What a harness listed for a new target's `Model` question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelListing {
    /// The harness.
    pub harness: HarnessKind,
    /// Its models, in its order.
    pub models: Vec<HarnessModel>,
    /// Why it listed none, as a line to show, such as `codex did not list its models: it did not
    /// answer within 15 seconds`.
    pub problem: Option<String>,
}

impl ModelListing {
    fn listed(harness: HarnessKind, models: Vec<HarnessModel>) -> Self {
        Self {
            harness,
            models,
            problem: None,
        }
    }

    fn failed(harness: HarnessKind, problem: &str) -> Self {
        Self {
            harness,
            models: Vec::new(),
            problem: Some(format!("{harness} did not list its models: {problem}")),
        }
    }
}

/// The listings of one walk of questions, at most one per harness, pending or done, so going back
/// lists nothing twice. Its holder calls [`ModelMemo::stop`] once the walk ends.
#[derive(Default)]
pub(crate) struct ModelMemo(Mutex<Vec<(HarnessKind, Entry)>>);

/// A listing of a [`ModelMemo`].
enum Entry {
    Done(ModelListing),
    /// Running on a thread of its own, which sends its listing once its program is reaped and its
    /// folder removed; the receiver is away while [`ModelMemo::wait`] awaits it.
    Pending {
        cancel: CancelToken,
        result: Option<oneshot::Receiver<ModelListing>>,
    },
}

impl ModelMemo {
    fn entries(&self) -> MutexGuard<'_, Vec<(HarnessKind, Entry)>> {
        self.0.lock().expect("the model listings are not poisoned")
    }

    /// Starts listing the models of `kind`, unless the walk did already: a fixed list is kept at
    /// once, and a query finds the program a run of the agent `identity` would start and runs it
    /// on a thread of its own.
    ///
    /// # Errors
    ///
    /// `interrupted` when the context is cancelled while the program is looked up.
    pub(crate) async fn start(
        &self,
        cx: &Context,
        kind: HarnessKind,
        config: Option<&Configuration>,
        identity: &str,
    ) -> Result<(), OpError> {
        if self.entries().iter().any(|(listed, _)| *listed == kind) {
            return Ok(());
        }
        let entry = match query_run(cx, kind, config, identity).await? {
            Err(listing) => Entry::Done(listing),
            Ok(run) => {
                let cancel = cx.cancel().child();
                let (sender, result) = oneshot::channel();
                let token = cancel.clone();
                let spawned =
                    thread::Builder::new()
                        .name("model-list".to_owned())
                        .spawn(move || {
                            let listing = match tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                            {
                                Ok(runtime) => runtime.block_on(run.run(&token)),
                                Err(error) => not_started(run.kind, &error),
                            };
                            // A walk that stopped waiting dropped the receiver.
                            let _ = sender.send(listing);
                        });
                match spawned {
                    Ok(_) => Entry::Pending {
                        cancel,
                        result: Some(result),
                    },
                    Err(error) => Entry::Done(not_started(kind, &error)),
                }
            }
        };
        self.entries().push((kind, entry));
        Ok(())
    }

    /// The listing of `kind`, which [`ModelMemo::start`] started, waiting for it with Fetching's
    /// progress while it runs; the walk keeps it, so a later pass gets the same rows.
    ///
    /// # Errors
    ///
    /// `interrupted` when the context is cancelled while it waits.
    ///
    /// # Panics
    ///
    /// When the listing of `kind` was not started.
    pub(crate) async fn wait(
        &self,
        cx: &Context,
        kind: HarnessKind,
    ) -> Result<ModelListing, OpError> {
        let mut receiver = {
            let mut entries = self.entries();
            let (_, entry) = entries
                .iter_mut()
                .find(|(listed, _)| *listed == kind)
                .expect("the listing was started");
            match entry {
                Entry::Done(listing) => return Ok(listing.clone()),
                Entry::Pending { result, .. } => result.take().expect("one wait at a time"),
            }
        };
        let listing = match receiver.try_recv() {
            Ok(listing) => Some(listing),
            Err(oneshot::error::TryRecvError::Closed) => None,
            Err(oneshot::error::TryRecvError::Empty) => {
                cx.emit(Event::Progress {
                    phase: Phase::Fetching,
                    subject: Some(format!("{kind}'s models")),
                });
                let got = tokio::select! {
                    got = &mut receiver => Some(got.ok()),
                    () = cx.cancel().cancelled() => None,
                };
                cx.emit(Event::PhaseEnded);
                let Some(listing) = got else {
                    // Kept for `stop`, which waits for the listing's end.
                    self.put_back(kind, receiver);
                    return Err(Cancelled.into());
                };
                listing
            }
        };
        // A cancel ends the listing too, which can send its "cancelled" problem before the wait
        // sees the cancel: the walk ends instead of showing it.
        cx.cancel().check()?;
        let listing =
            listing.unwrap_or_else(|| ModelListing::failed(kind, "its listing ended unexpectedly"));
        self.done(kind, listing.clone());
        Ok(listing)
    }

    fn put_back(&self, kind: HarnessKind, receiver: oneshot::Receiver<ModelListing>) {
        for (listed, entry) in self.entries().iter_mut() {
            if let (true, Entry::Pending { result, .. }) = (*listed == kind, entry) {
                *result = Some(receiver);
                return;
            }
        }
    }

    fn done(&self, kind: HarnessKind, listing: ModelListing) {
        for (listed, entry) in self.entries().iter_mut() {
            if *listed == kind {
                *entry = Entry::Done(listing);
                return;
            }
        }
    }

    /// Cancels every pending listing and waits until each one's program is reaped and its folder
    /// removed, so no listing of the walk runs once it returns.
    pub(crate) async fn stop(self) {
        let entries = std::mem::take(&mut *self.entries());
        for (_, entry) in entries {
            if let Entry::Pending { cancel, result } = entry {
                cancel.cancel();
                if let Some(result) = result {
                    // A dropped sender also means the thread ended.
                    let _ = result.await;
                }
            }
        }
    }
}

/// A memo dropped without [`ModelMemo::stop`], as after a panic, cancels its listings and waits
/// for none.
impl Drop for ModelMemo {
    fn drop(&mut self) {
        let entries = self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, entry) in entries.iter() {
            if let Entry::Pending { cancel, .. } = entry {
                cancel.cancel();
            }
        }
    }
}

/// The query that lists the models of `kind` with the program a run of the agent `identity` would
/// start, or the listing itself when nothing needs to run: a fixed list, none, or why a run would
/// refuse the program.
///
/// # Errors
///
/// As [`program_for_runs`].
async fn query_run(
    cx: &Context,
    kind: HarnessKind,
    config: Option<&Configuration>,
    identity: &str,
) -> Result<Result<QueryRun, ModelListing>, OpError> {
    let adapter = adapter_for(kind).expect("a listed harness has an adapter");
    let folder = new_folder(cx, kind);
    let models = match adapter.models(&folder) {
        ModelList::Query(query) => {
            return Ok(
                match program_for_runs(cx, adapter, config, identity).await? {
                    Ok(program) => Ok(QueryRun::new(cx, kind, program, folder, query)),
                    Err(refused) => {
                        Err(ModelListing::failed(kind, &Untrusted(refused).to_string()))
                    }
                },
            );
        }
        ModelList::Fixed(models) => models
            .iter()
            .map(|(name, description)| HarnessModel {
                name: (*name).to_owned(),
                description: (*description).to_owned(),
            })
            .collect(),
        ModelList::None => Vec::new(),
    };
    Ok(Err(ModelListing::listed(kind, models)))
}

/// Lists the models of `kind` for a target's `Details`, on the caller's runtime: the program a
/// run of a new target of `kind` with no agent's settings would start, with Fetching's progress
/// while it answers. A cancel of the context kills it.
///
/// # Errors
///
/// The errors of reading the configuration, and `interrupted` when the context is cancelled.
///
/// # Panics
///
/// When `kind` has no adapter, which no harness kind lacks.
pub async fn harness_models(cx: &Context, kind: HarnessKind) -> Result<ModelListing, OpError> {
    let read = load(cx)?;
    let run = match query_run(cx, kind, read.configuration(), "").await? {
        Ok(run) => run,
        Err(listing) => return Ok(listing),
    };
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(format!("{kind}'s models")),
    });
    let listing = run.run(cx.cancel()).await;
    cx.emit(Event::PhaseEnded);
    cx.cancel().check()?;
    Ok(listing)
}

/// The program a run of the agent `identity` with a new target of `adapter`'s harness would start,
/// found by the run's own lookup, its version probe in that run's environment (the defaults', the
/// harness's, and the agent's settings, and no target the file already has), with no install
/// offered, or why a run would refuse it.
///
/// # Errors
///
/// `interrupted` when the context is cancelled while a version is read, and an I/O error when no
/// run ID can be made for the probe's environment.
async fn program_for_runs(
    cx: &Context,
    adapter: &'static dyn Adapter,
    config: Option<&Configuration>,
    identity: &str,
) -> Result<Result<PathBuf, String>, OpError> {
    let kind = adapter.kind();
    let selection = match configured_selection(cx, adapter, config) {
        Ok(selection) => selection,
        Err(issue) => return Ok(Err(issue.message)),
    };
    // The new target replaces the one the agent or the defaults name, so none of the file's
    // targets applies.
    let config = config.map(|config| {
        let mut config = config.clone();
        config.defaults.target = None;
        if let Some(agent) = config.agents.get_mut(identity) {
            agent.value.target = None;
        }
        config
    });
    let rules = harness_rules();
    let inputs = RunInputs {
        identity,
        harness: Some(kind),
        adapters: &rules,
        ..RunInputs::default()
    };
    let settings = match resolve_run(config.as_ref(), &inputs) {
        Ok(settings) => settings,
        Err(error) => return Ok(Err(error.to_string())),
    };
    let run_id = RunId::from_random_bytes(pandra_fs::random_bytes()?);
    let config_file = cx
        .config_path()
        .filter(|_| config.is_some())
        .map(ConfigPath::path);
    let env = harness_env(cx, adapter, &settings, &run_id, config_file);
    let plan = plan_harness(
        cx,
        adapter,
        selection,
        (downloads_of(config.as_ref()), InstallConsent::Withheld),
        PreflightMode::Run,
        &env,
    )
    .await?;
    Ok(match (plan.harness, plan.problem, plan.pending) {
        (_, Some((issue, _)), _) => Err(issue.message),
        (Some(harness), None, None) => Ok(harness.path),
        _ => Err(format!("{kind} is not installed")),
    })
}

/// A new folder name for a listing of `kind` under the cache, unique in this process.
fn new_folder(cx: &Context, kind: HarnessKind) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    cx.dirs()
        .cache_dir()
        .join(LISTS_DIR)
        .join(format!("{kind}-{}-{n}", std::process::id()))
}

/// A query of a harness's models, ready to run without the context.
struct QueryRun {
    kind: HarnessKind,
    folder: PathBuf,
    spec: CaptureSpec,
    input: Vec<u8>,
    answered: fn(&[u8]) -> bool,
    parse: fn(&[u8]) -> Result<Vec<HarnessModel>, String>,
}

impl QueryRun {
    /// `program` run with the query's arguments in `folder`, with `PATH`, `HOME` set to the
    /// folder, and the query's variables alone.
    fn new(
        cx: &Context,
        kind: HarnessKind,
        program: PathBuf,
        folder: PathBuf,
        query: ModelQuery,
    ) -> Self {
        let mut env: Vec<(OsString, OsString)> = cx
            .env_vars()
            .get("PATH")
            .map(|path| ("PATH".into(), path.to_owned()))
            .into_iter()
            .collect();
        env.push(("HOME".into(), folder.clone().into_os_string()));
        env.extend(
            query
                .env
                .into_iter()
                .map(|(name, value)| (name.into(), value)),
        );
        Self {
            kind,
            spec: CaptureSpec {
                program,
                args: query.args,
                env,
                dir: Some(folder.clone()),
                timeout: wait(cx),
                max_output: MAX_MODELS_ANSWER,
            },
            folder,
            input: query.input,
            answered: query.answered,
            parse: query.parse,
        }
    }

    /// Runs the query in its folder, made afresh and removed once its program is reaped.
    async fn run(self, cancel: &CancelToken) -> ModelListing {
        if let Err(error) = make_folder(&self.folder) {
            return not_started(self.kind, &error);
        }
        let until = capture_until(&self.spec, &self.input, self.answered, cancel).await;
        // Codex keeps what it wrote in the folder, which nothing reads again, read-only directories
        // included; a folder that still cannot be removed is left, as a run's launch directory is.
        let _ = pandra_fs::remove_tree(&self.folder);
        let kind = self.kind;
        match until {
            Ok(Until::Answered(line)) => match (self.parse)(&line) {
                Ok(models) => ModelListing::listed(kind, models),
                Err(reason) => ModelListing::failed(
                    kind,
                    &format!("its answer could not be read: {}", Untrusted(reason)),
                ),
            },
            Ok(Until::TimedOut) => ModelListing::failed(
                kind,
                &format!("it did not answer within {} seconds", MODELS_WAIT.as_secs()),
            ),
            Ok(Until::Overflowed) => ModelListing::failed(
                kind,
                &format!("its answer was over {} KiB", MAX_MODELS_ANSWER / 1024),
            ),
            Ok(Until::Ended { status }) => {
                ModelListing::failed(kind, &format!("it exited with {}", status_text(status)))
            }
            Ok(Until::Cancelled) => ModelListing::failed(kind, "the listing was cancelled"),
            Err(BackendError::Spawn { source, .. }) => not_started(kind, &source),
            Err(error) => ModelListing::failed(
                kind,
                &format!("its answer could not be read: {}", Untrusted(error)),
            ),
        }
    }
}

fn not_started(kind: HarnessKind, error: &io::Error) -> ModelListing {
    ModelListing::failed(
        kind,
        &format!("it could not be started: {}", Untrusted(error)),
    )
}

/// An exit status as a sentence's end, such as `status 3`.
fn status_text(status: ExitStatus) -> String {
    match status {
        ExitStatus::Code(code) => format!("status {code}"),
        ExitStatus::Signal(signal) => format!("signal {signal}"),
    }
}

/// Makes `folder` afresh, readable by the user alone.
fn make_folder(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    if let Some(parent) = folder.parent() {
        fs::create_dir_all(parent)?;
    }
    DirBuilder::new().mode(0o700).create(folder)
}

/// The listing's time limit: 15 seconds, or what a test asked for.
fn wait(cx: &Context) -> Duration {
    #[cfg(feature = "failpoints")]
    if let Some(wait) = cx.model_list_wait() {
        return wait;
    }
    let _ = cx;
    MODELS_WAIT
}
