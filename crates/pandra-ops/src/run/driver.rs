//! The driver: one harness process run through its codec.
//!
//! A [`Controller`] owns a launched harness process: [`Controller::open`] waits for the
//! harness's readiness report, [`Controller::submit`]
//! hands it a prompt and drives the turn to its end, and [`Controller::close`] ends the process. Harness output is untrusted: its standard output
//! reaches records and events only through the codec, and its standard error only as a bounded
//! tail (and, with `-v`, as events that are never part of the JSON stream).
//!
//! Cancellation reaches every phase. The run's stop token, cancelled with the context's token or
//! by a stop request through the control socket, interrupts the turn and stops the harness on a
//! schedule of graces; the context's hard token skips every remaining wait.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_backend::{BackendError, ExitInfo, ExitStatus, HarnessProcess, StopSignal};
use pandra_fs::CancelToken;
use pandra_harness::{
    BackgroundWork, Codec, CodecEvent, CodecIo, FailureKind, HarnessFailure, HarnessReport,
    LineTooLong, McpServerStatus, McpStatus, ProtocolError, RequestAnswer, SignIn, SubmissionId,
    TurnEnd,
};
use pandra_protocol::{Outcome, SessionId, Usage};
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

use super::Run;
use super::mcp::{PlannedServer, mcp_wait};
use super::message::Inbound;
use super::report::{add_usage, mark_active};
use super::vm::start::{GuestLoss, VmRun, guest_loss};
use crate::policy::{PolicyCall, answer_policy_call};
use crate::{Context, OpError};

mod background;
mod denials;
mod error;
mod messages;
mod output;
mod policy;
mod ready;
pub(crate) mod requests;
pub(crate) mod server_dir;
mod wait;

pub(crate) use background::Waited;
use background::{Answers, WaitClock};
pub(crate) use denials::Denials;
pub(crate) use error::{DriveError, DriveErrorKind, FailureSteps};
use error::{ModeName, bypass_step};
use messages::{Messages, next_call};
pub(crate) use output::{Tail, lock, read_lines, read_tail};
pub(crate) use ready::{check_ready, decide_servers, effort_warning, refuse_listed_command};
pub(crate) use requests::Requests;
use requests::{Relayed, first_answer};

/// How many bytes are read from the harness's output at a time.
pub(crate) const READ_CHUNK: usize = 64 * 1024;

/// How many complete lines the reader of the harness's output keeps before the controller takes
/// them. Lines can be as long as the line limit, so the reader keeps few, and a harness that
/// writes faster than the controller reads waits on its pipe.
pub(crate) const LINES_AHEAD: usize = 1;

/// The exit code of a run whose harness failed without a code of its own to pass on.
const EXIT_FAILURE: u8 = 1;

/// What a shell adds to a signal's number for the exit code of a process the signal killed.
const SIGNAL_EXIT_BASE: i32 = 128;

/// The time limits and sizes the driver works with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DriverLimits {
    /// How long the harness has from its start to its readiness report.
    pub(crate) ready: Duration,
    /// How long an interrupted turn has to end before the harness is stopped.
    pub(crate) interrupt_grace: Duration,
    /// How long the harness has between SIGTERM and SIGKILL.
    pub(crate) term_grace: Duration,
    /// How long the harness has to exit once its input closed at the end of the conversation.
    pub(crate) close_grace: Duration,
    /// The most bytes a line of the harness's standard output may have.
    pub(crate) max_line: usize,
    /// How many of the last bytes of the harness's standard error are kept.
    pub(crate) stderr_tail: usize,
    /// How long the driver waits before it asks again about MCP servers that are still starting.
    pub(crate) mcp_poll: Duration,
    /// How long the wait for background work goes on without a turn while nothing holds it.
    pub(crate) background_idle: Duration,
    /// How long the wait for background work goes on after a turn during which a task ended, or a
    /// turn the harness took by itself, for a turn that starts just after it.
    pub(crate) follow_settle: Duration,
}

impl DriverLimits {
    /// The limits of real runs: a new harness home took Claude Code 7.3 seconds to start, so it
    /// has a minute; an interrupted turn has 10 seconds, the harness 10 seconds to exit once its
    /// input closed (it may finish background work) and 5 seconds between SIGTERM and SIGKILL;
    /// lines of up to 64 MiB, and the last 64 KiB of its error output; MCP servers still starting
    /// are asked about twice a second; background work is waited for up to 10 minutes without a
    /// turn, as `claude -p` waits, and 2 seconds after a turn during which a task ended or that
    /// the harness took by itself.
    pub(crate) const PRODUCTION: DriverLimits = DriverLimits {
        ready: Duration::from_secs(60),
        interrupt_grace: Duration::from_secs(10),
        term_grace: Duration::from_secs(5),
        close_grace: Duration::from_secs(10),
        max_line: 64 * 1024 * 1024,
        stderr_tail: 64 * 1024,
        mcp_poll: Duration::from_millis(500),
        background_idle: Duration::from_mins(10),
        follow_settle: Duration::from_secs(2),
    };
}

/// How a harness process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessEnd {
    /// Its exit.
    pub(crate) exit: ExitInfo,
    /// The last bytes of its standard error, as text with invalid UTF-8 replaced; untrusted.
    pub(crate) stderr_tail: String,
}

/// The exit code of a run whose harness failed: the harness's own code when it is not 0, 1 when
/// it is, and 128 plus N when a signal N that Pandra did not send killed it.
pub(crate) fn harness_exit_code(exit: &ExitInfo) -> u8 {
    match exit.status {
        ExitStatus::Code(code) if code != 0 => u8::try_from(code).unwrap_or(EXIT_FAILURE),
        ExitStatus::Signal(signal) if !exit.signalled_by_pandra => {
            u8::try_from(SIGNAL_EXIT_BASE.saturating_add(signal)).unwrap_or(EXIT_FAILURE)
        }
        ExitStatus::Code(_) | ExitStatus::Signal(_) => EXIT_FAILURE,
    }
}

/// A started harness spoken to through its codec, from its readiness report to its end.
///
/// A failed [`submit`](Self::submit) stops the harness; [`close`](Self::close) then returns how
/// it ended. Dropping the controller closes the harness's pipes and leaves it to end on its own.
#[derive(Debug)]
pub(crate) struct Controller {
    process: HarnessProcess,
    codec: Box<dyn Codec>,
    limits: DriverLimits,
    /// The harness's input; `None` once closed, or once a write to it failed.
    stdin: Option<ChildStdin>,
    /// The lines of the harness's output; the channel closes when the output ends.
    lines: mpsc::Receiver<Result<Vec<u8>, LineTooLong>>,
    stdout_reader: JoinHandle<()>,
    stderr_reader: Option<JoinHandle<()>>,
    tail: Arc<Mutex<Tail>>,
    /// Events the codec emitted that no call handled yet.
    backlog: VecDeque<CodecEvent>,
    /// The run's stop token.
    stop: CancelToken,
    denials: Denials,
    /// The harness's background work, as it last reported it.
    background: BackgroundWork,
    /// When the wait for background work ends without a turn.
    clock: WaitClock,
    /// The latest prompt submitted, whose turns a message taken during the wait continues.
    prompt: Option<SubmissionId>,
    /// Whether the run waits for the harness's background work, from which on a stop stops the
    /// harness at once.
    waiting: bool,
    /// The latest answer an output schema accepted, when the run has one.
    answers: Option<Box<Answers>>,
    /// How the harness ended, once a failure stopped it.
    end: Option<ProcessEnd>,
    /// How a person signs in when this launch needs another way than its adapter's.
    sign_in: Option<SignIn>,
    /// The VM of a run on the VM backend, whose stop or lost connection explains an end of the
    /// harness's ssh.
    guest: Option<Arc<VmRun>>,
    /// The conversation the harness named before it was ready, with its file when it said.
    conversation: Option<(String, Option<String>)>,
    /// Who answers the harness's requests during a turn.
    requests: Requests,
    /// The relayed requests of the current turn that wait for an answer.
    relayed: Vec<Relayed>,
    /// The current turn's own cancellation, which ends the turn and keeps the harness.
    turn_cancel: Option<CancelToken>,
    /// The commands the harness reported when it became ready.
    commands: Vec<String>,
    /// The messages of a headless run, from its inbox's arrival until the next prompt's turns
    /// end.
    messages: Option<Box<Messages>>,
    /// The messages the harness took that were not read.
    unread: usize,
    /// Whether the harness is stopped at once at the end, before it starts a turn for a message
    /// it took.
    stop_now: bool,
    /// The usage of the turns the last turn loop ended, every turn's together.
    ended_usage: Option<Usage>,
    /// The policy calls of a run whose VM has a network, which a turn and the wait for background
    /// work answer.
    policy: Option<mpsc::Receiver<PolicyCall>>,
    /// Whether a keeper keeps the run's host login, which reads the login again when the
    /// provider rejects it: a harness's retry of a rejected credential then goes on, since the
    /// retry can carry the renewed token, and the keeper stops the run when the login expired.
    login_kept: bool,
}

/// Whether a wait ends when the run's stop token is cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Soft {
    /// It does.
    Watch,
    /// It does not, because the cancellation is being acted on already.
    Ignore,
}

/// What the controller has to act on next.
#[derive(Debug)]
enum Next {
    /// The codec read an event from the harness's output.
    Event(CodecEvent),
    /// The harness's output ended.
    Ended,
    /// The harness broke its protocol.
    Broken(DriveErrorKind),
    /// The run's stop token was cancelled.
    Cancelled,
    /// The context's hard token was cancelled.
    HardCancelled,
    /// The deadline passed.
    Elapsed,
    /// The turn's own cancellation token was cancelled.
    TurnCancelled,
    /// The relayed request at this index was answered, or its answer sender dropped.
    Answered {
        index: usize,
        answer: Option<RequestAnswer>,
    },
    /// What reached the inbox: a message or outcomes to hand to the harness, or a change of the
    /// children.
    Message(Inbound),
    /// A change of the policy of the run's VM, or a report of it, to answer.
    Policy(PolicyCall),
}

/// How the harness is stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The end of a conversation: the input closed, the close grace, SIGTERM, the term grace,
    /// SIGKILL.
    Close,
    /// The input closed and SIGTERM at once, then the term grace and SIGKILL.
    Now,
    /// SIGTERM and SIGKILL back to back.
    Kill,
}

/// How far stopping the harness got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopping {
    /// The input is closed; SIGTERM follows at the instant.
    Closed(Instant),
    /// SIGTERM was sent; SIGKILL follows at the instant.
    Terminated(Instant),
    /// SIGKILL was sent.
    Killed,
}

impl Stopping {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Closed(at) | Self::Terminated(at) => Some(at),
            Self::Killed => None,
        }
    }
}

/// A turn that is being interrupted, and why.
#[derive(Debug)]
struct Interrupting {
    cause: DriveErrorKind,
    /// When the harness is stopped if the turn has not ended.
    until: Instant,
    /// Whether the harness stays for the next prompt once the turn ends in time: it does when
    /// the turn's own cancellation interrupted it.
    keep: bool,
}

impl Controller {
    /// Starts speaking to `process` through `codec` and waits for the harness's readiness report.
    ///
    /// When `run` is stopping before the report, the harness gets SIGTERM at once, since there is
    /// no turn to interrupt, and SIGKILL after the term grace.
    ///
    /// # Errors
    ///
    /// `interrupted` when the run is stopping, `launch_failed` when the report does not arrive in
    /// time, `harness_failed` (or the login codes) when the harness reports a failure to start,
    /// `harness_exited` when its output ends, and `harness_protocol_error` when it breaks its
    /// protocol; the harness is stopped in each case.
    ///
    /// # Panics
    ///
    /// When the pipes of `process` were taken already, or outside a tokio runtime.
    pub(crate) async fn open(
        cx: &Context,
        run: &Run,
        mut process: HarnessProcess,
        codec: Box<dyn Codec>,
        limits: DriverLimits,
    ) -> Result<(Controller, HarnessReport), DriveError> {
        let taken = "a started harness's pipes are taken once";
        let stdin = process.take_stdin().expect(taken);
        let stdout = process.take_stdout().expect(taken);
        let stderr = process.take_stderr().expect(taken);
        let (sender, lines) = mpsc::channel(LINES_AHEAD);
        let tail = Arc::new(Mutex::new(Tail::new(limits.stderr_tail)));
        let echo = (cx.verbosity() > 0).then(|| cx.shared_events());
        let mut controller = Controller {
            process,
            codec,
            limits,
            stdin: Some(stdin),
            lines,
            stdout_reader: tokio::spawn(read_lines(stdout, limits.max_line, sender)),
            stderr_reader: Some(tokio::spawn(read_tail(stderr, Arc::clone(&tail), echo))),
            tail,
            backlog: VecDeque::new(),
            stop: run.control().stop_token().clone(),
            denials: Denials::default(),
            background: BackgroundWork::default(),
            clock: WaitClock::new(Instant::now()),
            prompt: None,
            waiting: false,
            answers: None,
            end: None,
            sign_in: None,
            guest: run.vm().cloned(),
            conversation: None,
            requests: Requests::Headless,
            relayed: Vec::new(),
            turn_cancel: None,
            commands: Vec::new(),
            messages: None,
            unread: 0,
            stop_now: false,
            ended_usage: None,
            policy: None,
            login_kept: false,
        };
        let hard = cx.hard_cancel();
        let deadline = Instant::now() + limits.ready;
        let mut io = CodecIo::default();
        controller.codec.start(&mut io);
        let mut next = controller.send(hard, io.take_lines(), Soft::Watch).await;
        loop {
            let found = match next.take() {
                Some(found) => found,
                None => controller.next(hard, Soft::Watch, Some(deadline)).await,
            };
            let (kind, stop) = match found {
                Next::Event(CodecEvent::Ready(report)) => {
                    controller.commands.clone_from(&report.commands);
                    return Ok((controller, report));
                }
                // A harness that chooses the conversation's ID itself names it here.
                Next::Event(CodecEvent::Conversation { id, path }) => {
                    controller.conversation = Some((id, path));
                    continue;
                }
                Next::Event(CodecEvent::HarnessFailed(failure)) => {
                    (DriveErrorKind::Failed(failure), Stop::Close)
                }
                // A server that starts with the thread can ask before the report.
                Next::Event(CodecEvent::Request { id, request }) => {
                    next = controller
                        .answer_unattended(hard, &id, &request, Soft::Watch)
                        .await;
                    continue;
                }
                // Nothing else before the report concerns the run.
                Next::Event(_) => continue,
                Next::Elapsed => (DriveErrorKind::NotReady(limits.ready), Stop::Now),
                other => stopped(other),
            };
            return Err(controller.fail(hard, kind, stop).await);
        }
    }

    /// Asks the harness for the statuses of its MCP servers, `expected`, and asks again every
    /// [`DriverLimits::mcp_poll`] while one of them is still starting, until the servers' wait
    /// ends. With no servers, nothing is asked. An answer that does not come before the wait ends
    /// leaves the statuses the last answer gave, none at first.
    ///
    /// # Errors
    ///
    /// `interrupted` when the run is stopping, `harness_failed` when the harness reports a
    /// failure, `harness_exited` when its output ends, and `harness_protocol_error` when it breaks
    /// its protocol; the harness is stopped in each case.
    pub(crate) async fn servers(
        &mut self,
        cx: &Context,
        expected: &[PlannedServer],
    ) -> Result<Vec<McpServerStatus>, DriveError> {
        if expected.is_empty() {
            return Ok(Vec::new());
        }
        let hard = cx.hard_cancel();
        let deadline = Instant::now() + mcp_wait(expected);
        let mut statuses = Vec::new();
        loop {
            let mut io = CodecIo::default();
            if let Err(error) = self.codec.query_servers(&mut io) {
                let reason = format!("the harness cannot be asked about its MCP servers: {error}");
                let kind = DriveErrorKind::Protocol(ProtocolError { reason });
                return Err(self.fail(hard, kind, Stop::Now).await);
            }
            // A codec that knows the statuses itself answers at once.
            self.backlog.extend(io.take_events());
            let mut next = self.send(hard, io.take_lines(), Soft::Watch).await;
            let answered = loop {
                let found = match next.take() {
                    Some(found) => found,
                    None => self.next(hard, Soft::Watch, Some(deadline)).await,
                };
                let (kind, stop) = match found {
                    Next::Event(CodecEvent::McpServers(answer)) => break answer,
                    Next::Event(CodecEvent::HarnessFailed(failure)) => {
                        (DriveErrorKind::Failed(failure), Stop::Close)
                    }
                    // A server can ask before the prompt, and waits for the answer.
                    Next::Event(CodecEvent::Request { id, request }) => {
                        next = self
                            .answer_unattended(hard, &id, &request, Soft::Watch)
                            .await;
                        continue;
                    }
                    // Nothing else before the prompt concerns the run.
                    Next::Event(_) => continue,
                    Next::Elapsed => return Ok(statuses),
                    other => stopped(other),
                };
                return Err(self.fail(hard, kind, stop).await);
            };
            statuses = answered;
            let starting = expected.iter().any(|server| {
                statuses.iter().any(|status| {
                    status.name == server.name.as_str() && status.status == McpStatus::Pending
                })
            });
            let again = Instant::now() + self.limits.mcp_poll;
            if !starting || again >= deadline {
                return Ok(statuses);
            }
            self.read_until(hard, again).await?;
        }
    }

    /// Reads the harness's output until `again`, between two questions about its MCP servers: a
    /// codec that answers at once learns the statuses from it, and a request is answered as in
    /// the turn.
    ///
    /// # Errors
    ///
    /// As [`Self::servers`].
    async fn read_until(&mut self, hard: &CancelToken, again: Instant) -> Result<(), DriveError> {
        let (kind, stop) = loop {
            match self.next(hard, Soft::Watch, Some(again)).await {
                Next::Elapsed => return Ok(()),
                Next::Event(CodecEvent::HarnessFailed(failure)) => {
                    break (DriveErrorKind::Failed(failure), Stop::Close);
                }
                Next::Event(CodecEvent::Request { id, request }) => {
                    if let Some(found) = self
                        .answer_unattended(hard, &id, &request, Soft::Watch)
                        .await
                    {
                        break stopped(found);
                    }
                }
                Next::Event(_) => {}
                other => break stopped(other),
            }
        };
        Err(self.fail(hard, kind, stop).await)
    }

    /// Hands `prompt` to the harness as `submission` and drives the turn to its end.
    ///
    /// The harness's work is reported as `activity` events, its requests are answered as nobody
    /// can answer in a headless run, and the tools its permission system refused are counted. A
    /// rejected credential or a stopping run interrupts the turn through the harness's protocol;
    /// the turn then has the interrupt grace to end. With [`Requests::Relay`], the requests go to
    /// the caller instead and wait beside the harness's output. Cancelling `turn_cancel` answers
    /// the waiting requests as in a headless run and interrupts the turn; a turn that ends within
    /// the interrupt grace returns, and the harness stays for the next prompt.
    ///
    /// # Errors
    ///
    /// `harness_authentication_failed` or `interrupted` for an interrupted turn, `harness_exited` when the harness's output ends before the turn,
    /// `harness_failed` when it fails or refuses the prompt, `harness_protocol_error` when it
    /// breaks its protocol, and the record's error when a record cannot be written. Each stops
    /// the harness, as does a cancelled turn that does not end in time.
    ///
    /// # Panics
    ///
    /// When an earlier failure stopped the harness already.
    pub(crate) async fn submit(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: &SessionId,
        submission: SubmissionId,
        prompt: &str,
        turn_cancel: &CancelToken,
    ) -> Result<TurnEnd, DriveError> {
        assert!(
            self.end.is_none(),
            "a prompt is submitted only while the harness runs"
        );
        self.turn_cancel = Some(turn_cancel.clone());
        self.prompt = Some(submission);
        let submitted = self
            .submit_prompt(cx, run, session, submission, prompt)
            .await;
        // What still waits belongs to a turn that is over: the calls left in the inbox are
        // dropped with it, and a message the harness took is counted unread, unless the wait for
        // the harness's background work or the run's children, which takes messages too, follows
        // a completed turn. The run ends only once no child counts, in the same decision that
        // refuses the next.
        self.relayed.clear();
        self.turn_cancel = None;
        let completed = matches!(&submitted, Ok(turn) if turn.outcome == Outcome::Completed);
        if !(completed && (self.waits() || !self.end_children())) {
            self.settle_unread();
        }
        submitted
    }

    /// Answers the policy calls of `calls` during each turn and the wait for background work.
    pub(crate) fn set_policy(&mut self, calls: mpsc::Receiver<PolicyCall>) {
        self.policy = Some(calls);
    }

    /// Hands the requests of the turns from now on to `requests`; until then, and before the
    /// first turn, they are answered as in a headless run.
    pub(crate) fn set_requests(&mut self, requests: Requests) {
        self.requests = requests;
    }

    /// The commands the harness reported when it became ready, which a prompt may not start with
    /// where the harness reads them as such.
    pub(crate) fn commands(&self) -> &[String] {
        &self.commands
    }

    /// Whether the harness was stopped, after which nothing can be submitted.
    pub(crate) fn is_stopped(&self) -> bool {
        self.end.is_some()
    }

    /// Writes `prompt` as `submission` and drives its turn.
    async fn submit_prompt(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: &SessionId,
        submission: SubmissionId,
        prompt: &str,
    ) -> Result<TurnEnd, DriveError> {
        let hard = cx.hard_cancel();
        if hard.is_cancelled() {
            return Err(self
                .fail(hard, DriveErrorKind::Interrupted, Stop::Kill)
                .await);
        }
        if self.stop.is_cancelled() {
            return Err(self
                .fail(hard, DriveErrorKind::Interrupted, Stop::Now)
                .await);
        }
        let mut io = CodecIo::default();
        if let Err(error) = self.codec.submit(&submission, prompt, &mut io) {
            return Err(self
                .fail(hard, refused(error.to_string()), Stop::Close)
                .await);
        }
        // A prompt written only in part cannot be interrupted through the protocol.
        let Some(found) = self.send(hard, io.take_lines(), Soft::Watch).await else {
            return self.turn(cx, run, session, submission).await;
        };
        let (kind, stop) = stopped(found);
        Err(self.fail(hard, kind, stop).await)
    }

    /// The failure of a turn that `interrupted` stopped and that ended as `turn`. A run that is
    /// stopping stops the harness at once; any other ends the conversation.
    async fn interrupted(
        &mut self,
        hard: &CancelToken,
        interrupted: Interrupting,
        turn: TurnEnd,
    ) -> DriveError {
        let stop = if matches!(interrupted.cause, DriveErrorKind::Interrupted) {
            Stop::Now
        } else {
            Stop::Close
        };
        let mut error = self.fail(hard, interrupted.cause, stop).await;
        error.0.turn = Some(turn);
        error
    }

    /// Records what the harness said about the conversation during a turn.
    async fn record_conversation(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: &SessionId,
        event: &CodecEvent,
    ) -> Result<(), DriveError> {
        let written = match event {
            // The harness named the conversation after the prompt, as Claude Code does: the new
            // session is live.
            CodecEvent::Conversation { .. } => mark_active(cx, run, session),
            // The harness stored the conversation, which the record keeps durably, so that a
            // session whose run then dies can still be resumed.
            CodecEvent::Persisted if !run.session(session).resumable => {
                run.update_session(cx, session, |record| record.resumable = true)
            }
            _ => return Ok(()),
        };
        self.recorded(cx.hard_cancel(), written).await
    }

    /// Stops the harness when a record could not be written: the run cannot go on without it.
    async fn recorded(
        &mut self,
        hard: &CancelToken,
        written: Result<(), OpError>,
    ) -> Result<(), DriveError> {
        match written {
            Ok(()) => Ok(()),
            Err(error) => Err(self
                .fail(hard, DriveErrorKind::Record(error), Stop::Now)
                .await),
        }
    }

    /// The tool calls the harness's permission system refused.
    pub(crate) fn denials(&self) -> &Denials {
        &self.denials
    }

    /// The conversation the harness named before it was ready, once: its ID and its file.
    pub(crate) fn take_conversation(&mut self) -> Option<(String, Option<String>)> {
        self.conversation.take()
    }

    /// Lets the harness retry a rejected credential, which a keeper of the run's host login
    /// reads again.
    pub(crate) fn keep_login(&mut self) {
        self.login_kept = true;
    }

    /// Sets the launch's own way of signing in, which replaces its adapter's in errors.
    pub(crate) fn set_sign_in(&mut self, sign_in: Option<SignIn>) {
        self.sign_in = sign_in;
    }

    /// The launch's own way of signing in, when it has one.
    pub(crate) fn sign_in(&self) -> Option<SignIn> {
        self.sign_in
    }

    /// Ends the conversation: closes the harness's input and waits the close grace for it to
    /// exit, then sends SIGTERM, and SIGKILL after the term grace. A stopping run cuts the close
    /// grace short, and the context's hard token every wait; neither is a failure, because the
    /// turn is over and its answer given, so a cancellation here only shortens how long the
    /// harness has to exit. After a failed [`submit`](Self::submit), it returns how the harness
    /// ended.
    ///
    /// # Errors
    ///
    /// `io_error` when the harness cannot be waited for.
    pub(crate) async fn close(mut self, cx: &Context) -> Result<ProcessEnd, DriveError> {
        if let Some(end) = self.end.take() {
            return Ok(end);
        }
        let hard = cx.hard_cancel();
        let stop = if hard.is_cancelled() {
            Stop::Kill
        } else if self.stop.is_cancelled() || self.stop_now {
            Stop::Now
        } else {
            Stop::Close
        };
        let ended = self.shut_down(hard, stop).await;
        if let Some(loss) = self.guest_lost(&ended).await {
            return Err(DriveError::ended(
                DriveErrorKind::GuestLost(loss),
                ended.ok(),
            ));
        }
        ended.map_err(|error| DriveError::ended(DriveErrorKind::Wait(error), None))
    }

    /// How a guest process that ended as `ended` was lost, on the VM backend: the VM stopped, or
    /// the connection to it ended; `None` for a host run and for the harness's own end.
    async fn guest_lost(&self, ended: &Result<ProcessEnd, BackendError>) -> Option<GuestLoss> {
        let vm = self.guest.as_ref()?;
        guest_loss(vm, ended.as_ref().map(|end| &end.exit)).await
    }

    /// Asks the harness to stop the turn for `cause`, which the turn then has the interrupt grace
    /// to end.
    async fn interrupt(
        &mut self,
        hard: &CancelToken,
        cause: DriveErrorKind,
    ) -> Result<Interrupting, DriveError> {
        let mut io = CodecIo::default();
        if self.codec.interrupt(&mut io).is_err() {
            // The protocol has no turn to stop, so the harness is stopped instead.
            return Err(self.fail(hard, cause, Stop::Now).await);
        }
        let Some(found) = self.send(hard, io.take_lines(), Soft::Ignore).await else {
            return Ok(Interrupting {
                cause,
                until: Instant::now() + self.limits.interrupt_grace,
                keep: false,
            });
        };
        let (kind, stop) = stopped(found);
        Err(self.fail(hard, kind, stop).await)
    }

    /// Stops the harness as `stop` says and returns the failure `kind` with how it ended.
    async fn fail(&mut self, hard: &CancelToken, kind: DriveErrorKind, stop: Stop) -> DriveError {
        // Callers in the inbox are answered first, and a harness holding an accepted message is
        // not given the close grace, in which it could start that message's turn.
        self.settle_unread();
        let stop = if stop == Stop::Close && self.stop_now {
            Stop::Now
        } else {
            stop
        };
        let ended = self.shut_down(hard, stop).await;
        // A lost guest is why the harness's output ended, unless the run was stopping anyway.
        let kind = match self.guest_lost(&ended).await {
            Some(loss) if !matches!(kind, DriveErrorKind::Interrupted) => {
                DriveErrorKind::GuestLost(loss)
            }
            _ => kind,
        };
        // When the harness cannot be waited for, the failure that made the driver stop is still
        // the one to report.
        let end = ended.ok();
        self.end.clone_from(&end);
        DriveError::ended(kind, end)
    }

    /// Takes the next event the codec reads from the harness's output, feeding it lines and
    /// writing what it answers, until an event, the end of the output, a cancellation, or
    /// `deadline`.
    async fn next(&mut self, hard: &CancelToken, soft: Soft, deadline: Option<Instant>) -> Next {
        loop {
            if let Some(event) = self.backlog.pop_front() {
                if let CodecEvent::Background(work) = event {
                    self.take_background(work);
                }
                return Next::Event(event);
            }
            let takes_message = self.takes_message(soft);
            // A turn being interrupted still answers, so it reads whatever `soft` is.
            let takes_policy =
                self.policy.is_some() && (self.turn_cancel.is_some() || self.waiting);
            let line = tokio::select! {
                biased;
                () = hard.cancelled() => return Next::HardCancelled,
                () = self.stop.cancelled(), if soft == Soft::Watch || self.stops_at_once() => {
                    return Next::Cancelled;
                }
                () = cancelled(self.turn_cancel.as_ref()), if soft == Soft::Watch => {
                    return Next::TurnCancelled;
                }
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    return Next::Elapsed;
                }
                call = next_policy(self.policy.as_mut()), if takes_policy => {
                    // Nobody can send any more.
                    let Some(call) = call else {
                        self.policy = None;
                        continue;
                    };
                    return Next::Policy(call);
                }
                (index, answer) = first_answer(&mut self.relayed), if !self.relayed.is_empty() => {
                    return Next::Answered { index, answer };
                }
                call = next_call(self.messages.as_deref_mut()), if takes_message => {
                    return Next::Message(call);
                }
                line = self.lines.recv() => line,
            };
            let line = match line {
                None => return Next::Ended,
                Some(Err(too_long)) => return Next::Broken(DriveErrorKind::LineTooLong(too_long)),
                Some(Ok(line)) => line,
            };
            let mut io = CodecIo::default();
            if let Err(error) = self.codec.receive(&line, &mut io) {
                return Next::Broken(DriveErrorKind::Protocol(error));
            }
            self.backlog.extend(io.take_events());
            if let Some(stopped) = self.send(hard, io.take_lines(), soft).await {
                return stopped;
            }
        }
    }

    /// What [`next`](Self::next) takes, `pending` first when it is set, with each policy call
    /// answered for `run` on the way.
    async fn next_answering(
        &mut self,
        (cx, run): (&Context, &Run),
        (hard, soft, deadline): (&CancelToken, Soft, Option<Instant>),
        pending: &mut Option<Next>,
    ) -> Next {
        loop {
            let found = match pending.take() {
                Some(found) => found,
                None => self.next(hard, soft, deadline).await,
            };
            match found {
                Next::Policy(call) => answer_policy_call(cx, run, call),
                other => return other,
            }
        }
    }

    /// Writes `lines` to the harness's input, each with its line end; the cancellation that
    /// stopped the writing, when one did.
    ///
    /// A failed write closes the input, and the lines from there on are dropped: a harness that
    /// stopped reading may have reported, or exited after its report, and the end of its output,
    /// not the write, says which. The messages the harness has not answered are no longer waited
    /// for.
    async fn send(&mut self, hard: &CancelToken, lines: Vec<Vec<u8>>, soft: Soft) -> Option<Next> {
        let watch = soft == Soft::Watch || self.stops_at_once();
        for mut line in lines {
            let stdin = self.stdin.as_mut()?;
            line.push(b'\n');
            // A harness that stops reading must not keep a stopping run waiting.
            let written = tokio::select! {
                biased;
                () = hard.cancelled() => return Some(Next::HardCancelled),
                () = self.stop.cancelled(), if watch => return Some(Next::Cancelled),
                written = stdin.write_all(&line) => written,
            };
            if written.is_err() {
                self.stdin = None;
                self.input_closed();
            }
        }
        None
    }

    /// Stops the harness on the schedule `stop` starts, and waits for its end. A stopping run
    /// cuts the close grace short, and the hard token sends SIGKILL at once.
    async fn shut_down(
        &mut self,
        hard: &CancelToken,
        stop: Stop,
    ) -> Result<ProcessEnd, BackendError> {
        self.stdin = None;
        let mut stopping = match stop {
            Stop::Close => Stopping::Closed(Instant::now() + self.limits.close_grace),
            Stop::Now => self.terminate(),
            Stop::Kill => {
                self.terminate();
                self.kill()
            }
        };
        let mut draining = true;
        let exit = loop {
            let deadline = stopping.deadline();
            tokio::select! {
                biased;
                exit = self.process.wait() => break exit?,
                () = hard.cancelled(), if stopping != Stopping::Killed => {
                    if matches!(stopping, Stopping::Closed(_)) {
                        self.terminate();
                    }
                    stopping = self.kill();
                }
                () = self.stop.cancelled(), if matches!(stopping, Stopping::Closed(_)) => {
                    stopping = self.terminate();
                }
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    stopping = match stopping {
                        Stopping::Closed(_) => self.terminate(),
                        Stopping::Terminated(_) | Stopping::Killed => self.kill(),
                    };
                }
                // Output nobody reads any more is taken, so the harness never waits on its pipe.
                line = self.lines.recv(), if draining => draining = line.is_some(),
            }
        };
        if let Some(mut reader) = self.stderr_reader.take() {
            // A signal went to the whole process group, so the pipe closes at once unless a
            // process left the group or the harness exited by itself and left one; the tail read
            // so far is kept.
            tokio::select! {
                biased;
                _ = &mut reader => {}
                () = hard.cancelled() => reader.abort(),
                () = tokio::time::sleep(self.limits.term_grace) => reader.abort(),
            }
        }
        let stderr_tail = lock(&self.tail).lossy_text();
        Ok(ProcessEnd { exit, stderr_tail })
    }

    /// Sends SIGTERM; SIGKILL follows after the term grace.
    fn terminate(&mut self) -> Stopping {
        self.process.signal(StopSignal::Term);
        Stopping::Terminated(Instant::now() + self.limits.term_grace)
    }

    /// Sends SIGKILL. SIGTERM went first: a second one could make a harness that handles it
    /// exit by itself, as if Pandra had not killed it.
    fn kill(&mut self) -> Stopping {
        self.process.signal(StopSignal::Kill);
        Stopping::Killed
    }
}

/// The reader tasks end with the controller; the harness's pipes close with them.
impl Drop for Controller {
    fn drop(&mut self) {
        self.stdout_reader.abort();
        if let Some(reader) = &self.stderr_reader {
            reader.abort();
        }
    }
}

/// The failure of a harness that refused a prompt for `reason`.
fn refused(reason: String) -> DriveErrorKind {
    DriveErrorKind::Failed(HarnessFailure {
        kind: FailureKind::Other,
        message: reason,
    })
}

/// The failure and the way to stop the harness for the end of a wait that is neither an event
/// nor a deadline, which each caller handles in its own way.
fn stopped(next: Next) -> (DriveErrorKind, Stop) {
    match next {
        Next::Ended => (DriveErrorKind::Exited, Stop::Close),
        Next::Broken(kind) => (kind, Stop::Now),
        Next::Cancelled => (DriveErrorKind::Interrupted, Stop::Now),
        Next::HardCancelled => (DriveErrorKind::Interrupted, Stop::Kill),
        Next::Event(_)
        | Next::Elapsed
        | Next::TurnCancelled
        | Next::Answered { .. }
        | Next::Message(_)
        | Next::Policy(_) => {
            unreachable!("callers handle events, deadlines, and what only a turn waits for")
        }
    }
}

/// `usage` with the usage of `earlier` turns added, when there were any.
fn summed(usage: Usage, earlier: Option<Usage>) -> Usage {
    earlier.map_or(usage, |earlier| add_usage(earlier, usage))
}

/// The next policy call of `calls`; `None` once nobody can send.
pub(crate) async fn next_policy(
    calls: Option<&mut mpsc::Receiver<PolicyCall>>,
) -> Option<PolicyCall> {
    match calls {
        Some(calls) => calls.recv().await,
        None => std::future::pending().await,
    }
}

/// Waits until `token` is cancelled; forever without one.
async fn cancelled(token: Option<&CancelToken>) {
    match token {
        Some(token) => token.cancelled().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
