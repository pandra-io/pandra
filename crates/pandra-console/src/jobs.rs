//! The threads the console's operations run on, so the screen keeps drawing while they work.
//!
//! Each job runs on a thread of its own with a current-thread runtime, as the command line runs a
//! command, in a clone of the console's context with a child of its cancellation token. A load
//! reads what a screen shows; a mutation changes something, such as a save or a pull. Loads are
//! numbered per screen, so a result that a newer load replaced is dropped when it arrives, and
//! a result of a screen the user left is dropped too. At most [`MAX_LOADS`] load threads exist at
//! once, since a thread ends only when its operation does. Mutations run one at a time.

#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use pandra_fs::CancelToken;
use pandra_ops::{Context, EventSink, OpError};
use pandra_protocol::{ErrorCode, Event};
use tokio::runtime::Builder;

use crate::prompter::ConsolePrompter;
use crate::text::{ErrorView, Naming, error_view};
use crate::widgets::question::zones::Checklist;

/// The most load threads that exist at once, those of screens already left included.
pub(crate) const MAX_LOADS: usize = 4;

/// How long closing waits for the jobs after it cancels them, since some reads never see the
/// cancellation, such as a `file` source's read of a FIFO.
pub(crate) const CLOSE_WAIT: Duration = Duration::from_secs(10);

/// How often closing looks again whether a save it waits for past the deadline still writes.
const WRITES_POLL: Duration = Duration::from_millis(50);

/// A screen of the console, by the number it got when it was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ScreenId(pub(crate) u64);

impl ScreenId {
    /// A number no other screen of the process has.
    pub(crate) fn next() -> Self {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

/// What a job produced: the operation's value, which its screen knows the type of, or its error.
pub(crate) type JobOutput = Result<Box<dyn Any + Send>, OpError>;

/// The future a job's work returns; it runs on the job's own thread, so it need not be `Send`.
type Work = Box<dyn FnOnce(Context) -> Pin<Box<dyn Future<Output = JobOutput>>> + Send>;

/// What a job's value says of its operation's failure, for a change whose screen was left.
type Describe = fn(&(dyn Any + Send)) -> Option<ErrorView>;

/// A job's value that carries its operation's result, such as a save's.
pub(crate) trait Failure {
    /// The operation's error, when it failed.
    fn failure(&self) -> Option<&OpError>;
}

/// The error of a `T` that failed.
fn failure_of<T: Failure + 'static>(value: &(dyn Any + Send)) -> Option<ErrorView> {
    value.downcast_ref::<T>()?.failure().map(error_view)
}

/// An operation to run on a thread of its own.
pub(crate) struct Job {
    work: Work,
    describe: Describe,
    /// Whether it streams for as long as its screen is shown, such as a followed log, which
    /// forgetting the screen cancels.
    stream: bool,
    /// What a change is about, which the pop-up of its questions shows, such as `Set up REF`.
    title: Option<Naming>,
    /// The checklist of the fix it is a step of, which the pop-up of its questions shows on top.
    checklist: Option<Checklist>,
    /// The title of the picker that opened it, which the pop-up of its questions names in a
    /// `For` row.
    opener: Option<String>,
}

impl Job {
    /// A job that runs `work` with the console's context and gives its screen the value.
    pub(crate) fn new<F, Fut, T>(work: F) -> Self
    where
        F: FnOnce(Context) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, OpError>> + 'static,
        T: Send + 'static,
    {
        Self {
            describe: |_| None,
            stream: false,
            title: None,
            checklist: None,
            opener: None,
            work: Box::new(move |cx| {
                Box::pin(async move {
                    let value = work(cx).await?;
                    let value: Box<dyn Any + Send> = Box::new(value);
                    Ok(value)
                })
            }),
        }
    }
}

impl Job {
    /// The job, as a stream that goes on while its screen is shown: a load that counts as one of
    /// [`MAX_LOADS`] for as long as it runs, cancelled when its screen is forgotten or streams
    /// again.
    pub(crate) fn streaming(self) -> Self {
        Self {
            stream: true,
            ..self
        }
    }

    /// The job, as a change about `title`, already escaped, which the pop-up of its questions
    /// shows.
    pub(crate) fn titled(self, title: impl Into<Naming>) -> Self {
        Self {
            title: Some(title.into()),
            ..self
        }
    }

    /// The job, as a step of a fix whose checklist the pop-up of its questions shows on top.
    pub(crate) fn with_checklist(self, checklist: Checklist) -> Self {
        Self {
            checklist: Some(checklist),
            ..self
        }
    }

    /// The job, as a change the picker titled `opener` opened, which the pop-up of its questions
    /// names in a `For` row.
    pub(crate) fn with_opener(self, opener: String) -> Self {
        Self {
            opener: Some(opener),
            ..self
        }
    }

    /// The job, whose value is a `T` that says whether its operation failed.
    pub(crate) fn failing<T: Failure + 'static>(self) -> Self {
        Self {
            describe: failure_of::<T>,
            ..self
        }
    }
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Job")
    }
}

/// The value of a job whose operation gives `T`, or its error.
pub(crate) fn value<T: 'static>(output: JobOutput) -> Result<T, ErrorView> {
    match output {
        Ok(value) => value
            .downcast::<T>()
            .map(|value| *value)
            .map_err(|_| ErrorView::failed("the operation gave another value")),
        Err(error) => Err(error_view(&error)),
    }
}

/// What kind of job finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A load, numbered among its screen's loads.
    Load {
        /// Its number; a larger one started later.
        generation: u64,
    },
    /// A mutation.
    Mutation,
}

/// A job that finished.
#[derive(Debug)]
pub(crate) struct Finished {
    /// The screen that started it.
    pub(crate) owner: ScreenId,
    /// Whether it loaded or changed something.
    pub(crate) kind: Kind,
    /// What it produced.
    pub(crate) output: JobOutput,
    /// The error of an operation whose failure its value carries.
    pub(crate) failure: Option<Box<ErrorView>>,
    thread: ThreadId,
}

/// What arrived from the jobs.
#[derive(Debug)]
pub(crate) enum Arrival {
    /// A load that a newer load of its screen replaced, or whose screen was left: dropped.
    Stale,
    /// A change that closing its pop-up cancelled: dropped, and the progress it showed ends.
    Cancelled,
    /// A result for its screen, or, for a mutation of a screen that was left, for a notice.
    Result(Finished),
}

/// The loads of one screen.
#[derive(Debug, Default)]
struct Loads {
    /// The number of the newest load started.
    newest: u64,
    /// How many of its loads still run.
    running: usize,
}

/// The console's jobs.
#[derive(Debug)]
pub(crate) struct Jobs {
    cx: Context,
    cancel: CancelToken,
    sender: Sender<Finished>,
    receiver: Receiver<Finished>,
    threads: HashMap<ThreadId, (JoinHandle<()>, Kind)>,
    /// The loads of each screen on the stack.
    screens: HashMap<ScreenId, Loads>,
    /// How many load threads run, those of screens left included.
    loads: usize,
    /// The last number a load got, across the console.
    generation: u64,
    /// The cancel token of each screen's stream.
    streams: HashMap<ScreenId, CancelToken>,
    mutating: bool,
    /// The title of the change that runs.
    title: Option<Naming>,
    /// The checklist of the fix whose step runs.
    checklist: Option<Checklist>,
    /// The title of the picker that opened the change that runs.
    opener: Option<String>,
    /// Where each job asks its questions, through a prompter of its own.
    prompter: ConsolePrompter,
    /// The pop-up whose opening change runs, and that change's token, which closing it cancels.
    opening: Option<(ScreenId, CancelToken)>,
}

impl Jobs {
    /// The jobs of a console whose operations run in `cx` and ask through `prompter`, cancelled
    /// when `cancel` is.
    pub(crate) fn new(cx: Context, prompter: ConsolePrompter, cancel: CancelToken) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            cx: cx.with_prompter(Arc::new(prompter.clone())),
            prompter,
            opening: None,
            cancel,
            sender,
            receiver,
            threads: HashMap::new(),
            screens: HashMap::new(),
            loads: 0,
            generation: 0,
            streams: HashMap::new(),
            mutating: false,
            title: None,
            checklist: None,
            opener: None,
        }
    }

    /// The context the jobs run in.
    pub(crate) fn context(&self) -> &Context {
        &self.cx
    }

    /// Whether a load of `owner` still runs.
    pub(crate) fn loading(&self, owner: ScreenId) -> bool {
        self.screens
            .get(&owner)
            .is_some_and(|loads| loads.running > 0)
    }

    /// Starts `job` as a load of `owner`, unless [`MAX_LOADS`] loads run already; returns whether
    /// it started.
    pub(crate) fn load(&mut self, owner: ScreenId, job: Job) -> bool {
        if self.loads >= MAX_LOADS {
            return false;
        }
        self.generation += 1;
        let generation = self.generation;
        let loads = self.screens.entry(owner).or_default();
        loads.newest = generation;
        loads.running += 1;
        self.loads += 1;
        let cancel = self.cancel.child();
        if job.stream
            && let Some(earlier) = self.streams.insert(owner, cancel.clone())
        {
            // A stream started again replaces the one before it.
            earlier.cancel();
        }
        self.spawn(owner, Kind::Load { generation }, job, cancel);
        true
    }

    /// Starts `job` as a mutation of `owner`, unless another mutation runs; returns whether it
    /// started.
    pub(crate) fn mutate(&mut self, owner: ScreenId, job: Job) -> bool {
        self.start_mutation(owner, job).is_some()
    }

    /// Starts `job` as the mutation the pop-up `owner` opens with, unless another mutation runs,
    /// which closing the pop-up cancels; returns whether it started.
    pub(crate) fn open(&mut self, owner: ScreenId, job: Job) -> bool {
        let Some(cancel) = self.start_mutation(owner, job) else {
            return false;
        };
        self.opening = Some((owner, cancel));
        true
    }

    /// Starts `job` as a mutation of `owner` unless another runs, and returns its token.
    fn start_mutation(&mut self, owner: ScreenId, job: Job) -> Option<CancelToken> {
        if self.mutating {
            return None;
        }
        self.mutating = true;
        self.title.clone_from(&job.title);
        self.checklist.clone_from(&job.checklist);
        self.opener.clone_from(&job.opener);
        let cancel = self.cancel.child();
        self.spawn(owner, Kind::Mutation, job, cancel.clone());
        Some(cancel)
    }

    /// Forgets the loads of `owner`, which was closed or left the main pane, so that their
    /// results are dropped, and cancels its stream and the change it opened with.
    pub(crate) fn forget(&mut self, owner: ScreenId) {
        self.screens.remove(&owner);
        if let Some(stream) = self.streams.remove(&owner) {
            stream.cancel();
        }
        if let Some((opened, cancel)) = &self.opening
            && *opened == owner
        {
            cancel.cancel();
        }
    }

    /// Waits at most `wait` for a job to finish.
    pub(crate) fn receive(&mut self, wait: Duration) -> Option<Arrival> {
        let finished = match self.receiver.recv_timeout(wait) {
            Ok(finished) => finished,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
        };
        if let Some((thread, _)) = self.threads.remove(&finished.thread) {
            // It sent its result last, so it ends at once; a thread that panicked has nothing
            // more to give.
            let _ = thread.join();
        }
        match finished.kind {
            Kind::Mutation => {
                self.mutating = false;
                self.title = None;
                self.checklist = None;
                self.opener = None;
                // An opening change only reads and asks, so one its closed pop-up cancelled has
                // nothing to report.
                if self
                    .opening
                    .take()
                    .is_some_and(|(_, cancel)| cancel.is_cancelled())
                {
                    return Some(Arrival::Cancelled);
                }
                Some(Arrival::Result(finished))
            }
            Kind::Load { generation } => {
                self.loads -= 1;
                let Some(loads) = self.screens.get_mut(&finished.owner) else {
                    return Some(Arrival::Stale);
                };
                loads.running -= 1;
                if generation == loads.newest {
                    Some(Arrival::Result(finished))
                } else {
                    Some(Arrival::Stale)
                }
            }
        }
    }

    /// The title of the change that runs, when it has one.
    pub(crate) fn title(&self) -> Option<&Naming> {
        self.title.as_ref()
    }

    /// The checklist of the fix whose step runs, when one does.
    pub(crate) fn checklist(&self) -> Option<&Checklist> {
        self.checklist.as_ref()
    }

    /// The title of the picker that opened the change that runs, when one did.
    pub(crate) fn opener(&self) -> Option<&str> {
        self.opener.as_deref()
    }

    /// Whether `thread` is the thread of the mutation that runs.
    pub(crate) fn mutation(&self, thread: ThreadId) -> bool {
        matches!(self.threads.get(&thread), Some((_, Kind::Mutation)))
    }

    /// Whether any job runs.
    pub(crate) fn running(&self) -> bool {
        !self.threads.is_empty()
    }

    /// Cancels every job and waits at most `wait` for them, joining each thread that finished,
    /// and past `wait` for a save whose writes have started, until they end, so that closing never
    /// cuts a save between its keychain writes and its file. The cancel is the decision: from it
    /// on no save starts writing, so once none writes at the deadline none will. A thread still
    /// blocked then, before its writes, is left to end with the process.
    pub(crate) fn close(&mut self, wait: Duration) {
        self.cancel.cancel();
        let deadline = Instant::now() + wait;
        while self.running() {
            let left = deadline.saturating_duration_since(Instant::now());
            let wait = if !left.is_zero() {
                left
            } else if self.cancel.writing() {
                WRITES_POLL
            } else {
                break;
            };
            self.receive(wait);
        }
    }

    fn spawn(&mut self, owner: ScreenId, kind: Kind, job: Job, cancel: CancelToken) {
        // Its questions go with its token, so a cancelled job asks nothing.
        let prompter = Arc::new(self.prompter.for_job(cancel.clone()));
        let cx = self.cx.clone().with_prompter(prompter).with_cancel(cancel);
        let sender = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("console-job".to_owned())
            .spawn(move || {
                let output = match Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => {
                        // A panic is the job's result, so its screen shows it and the counts of
                        // loads and changes stay right.
                        let output = panic::catch_unwind(AssertUnwindSafe(|| {
                            runtime.block_on((job.work)(cx))
                        }))
                        .unwrap_or_else(|_| Err(panicked()));
                        // A blocking read the operation left behind must not hold the thread.
                        runtime.shutdown_background();
                        output
                    }
                    Err(error) => Err(no_runtime(&error)),
                };
                let failure = output
                    .as_ref()
                    .ok()
                    .and_then(|value| (job.describe)(value.as_ref()))
                    .map(Box::new);
                // The console may have closed; nobody waits for the result then.
                let _ = sender.send(Finished {
                    owner,
                    kind,
                    output,
                    failure,
                    thread: thread::current().id(),
                });
            });
        match spawned {
            Ok(thread) => {
                self.threads.insert(thread.thread().id(), (thread, kind));
            }
            Err(error) => {
                // Sent as the job's result, so its screen shows it and the counts stay right.
                let _ = self.sender.send(Finished {
                    owner,
                    kind,
                    output: Err(no_thread(&error)),
                    failure: None,
                    thread: thread::current().id(),
                });
            }
        }
    }
}

/// An event sink for the jobs' contexts, and where its events arrive, each with the thread that
/// emitted it: the console shows their warnings and notices in its bottom line, and the progress
/// of a mutation's thread while it runs.
pub(crate) fn events() -> (Arc<dyn EventSink>, Receiver<(ThreadId, Event)>) {
    let (sender, receiver) = mpsc::channel();
    (Arc::new(ConsoleEvents(sender)), receiver)
}

/// Sends an operation's events to the console's thread.
#[derive(Debug)]
struct ConsoleEvents(Sender<(ThreadId, Event)>);

impl EventSink for ConsoleEvents {
    fn emit(&self, event: Event) {
        // An operation emits on its job's thread, since a job's runtime runs on that one thread.
        // The console may have closed; nobody shows the event then.
        let _ = self.0.send((thread::current().id(), event));
    }
}

fn no_runtime(error: &std::io::Error) -> OpError {
    OpError::new(
        ErrorCode::IoError,
        format!("cannot start the operation's runtime: {error}"),
    )
}

fn panicked() -> OpError {
    OpError::new(
        ErrorCode::IoError,
        "the operation stopped on an internal error",
    )
}

fn no_thread(error: &std::io::Error) -> OpError {
    OpError::new(
        ErrorCode::IoError,
        format!("cannot start the operation's thread: {error}"),
    )
}
