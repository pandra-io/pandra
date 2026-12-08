//! Running a bash script, or a program with arguments and a standard input, in a process group of
//! its own, passing on each line it writes as it arrives, and keeping its standard output up to a
//! limit.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use pandra_fs::CancelToken;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin, Command};
use tokio::time::{Instant, sleep_until};

use crate::launch::{BackendError, ExitStatus, io_error, process_id};

/// The longest unfinished line passed on whole; a longer one is cut into lines of at most this
/// many bytes.
pub const MAX_LINE_BYTES: usize = 65_536;

/// How many bytes one read of a stream takes at most.
const READ_CHUNK: usize = 8_192;

/// The longest UTF-8 encoding of a character, less one: how far back from a cut a character that
/// does not fit can begin.
const MAX_CHAR_TAIL: usize = 3;

/// The exit status that a signal `N` stands for, as `128 + N`, the way a shell reports it.
const SIGNAL_STATUS_BASE: i32 = 128;

/// A bash script to run.
pub struct ScriptSpec {
    /// The `bash` to run it with.
    pub program: PathBuf,
    /// The script, passed to bash with `-c`.
    pub script: String,
    /// The directory it runs in.
    pub dir: PathBuf,
    /// Its whole environment.
    pub env: Vec<(OsString, OsString)>,
    /// The most bytes of its standard output that are kept, past which the run is stopped; `None`
    /// keeps none and sets no limit.
    pub keep_stdout: Option<usize>,
    /// How long a stopped script's process group has after SIGTERM before it gets SIGKILL.
    pub term_grace: Duration,
    /// How long, once bash has ended, a process it left may hold its output open before the group
    /// gets SIGKILL.
    pub drain: Duration,
}

/// Shows the environment by variable name only: values can be credentials.
impl fmt::Debug for ScriptSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("ScriptSpec")
            .field("program", &self.program)
            .field("script", &self.script)
            .field("dir", &self.dir)
            .field("env", &env)
            .field("keep_stdout", &self.keep_stdout)
            .field("term_grace", &self.term_grace)
            .field("drain", &self.drain)
            .finish()
    }
}

/// A program to run in a process group of its own, as [`run_program`] runs it.
pub struct ProgramSpec {
    /// The program.
    pub program: PathBuf,
    /// Its arguments, passed as they are.
    pub args: Vec<OsString>,
    /// Written to its standard input, which is then closed; `None` gives it an empty standard
    /// input.
    pub stdin: Option<Vec<u8>>,
    /// Where its standard error goes.
    pub stderr: StderrTo,
    /// The directory it runs in.
    pub dir: PathBuf,
    /// Its whole environment.
    pub env: Vec<(OsString, OsString)>,
    /// The most bytes of its standard output that are kept, past which the run is stopped; `None`
    /// keeps none and sets no limit.
    pub keep_stdout: Option<usize>,
    /// How long a stopped program's process group has after SIGTERM before it gets SIGKILL.
    pub term_grace: Duration,
    /// How long, once the program has ended, a process it left may hold its output open before the
    /// group gets SIGKILL.
    pub drain: Duration,
}

/// Shows the environment by variable name only, and the arguments and the standard input by their
/// count and length only: each can carry a credential.
impl fmt::Debug for ProgramSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("ProgramSpec")
            .field("program", &self.program)
            .field("args", &self.args.len())
            .field("stdin", &self.stdin.as_ref().map(Vec::len))
            .field("stderr", &self.stderr)
            .field("dir", &self.dir)
            .field("env", &env)
            .field("keep_stdout", &self.keep_stdout)
            .field("term_grace", &self.term_grace)
            .field("drain", &self.drain)
            .finish()
    }
}

/// Where a program's standard error goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StderrTo {
    /// Read, and passed on line by line with standard output's lines, as [`run_script`] does.
    Lines,
    /// The caller's own standard error, which the program writes itself.
    Inherit,
}

/// How a program ended and the bytes of its standard output that were kept.
#[derive(Debug, PartialEq, Eq)]
pub struct ProgramRun {
    /// How it ended.
    pub end: ScriptEnd,
    /// The first [`ProgramSpec::keep_stdout`] bytes of its standard output, as read, when it asked
    /// for them; only what was read before a stop, when Pandra stopped it.
    pub stdout: Option<Vec<u8>>,
}

/// How a script ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptEnd {
    /// It exited with this status, or with 128 plus the signal that ended it.
    Exited(i32),
    /// Pandra stopped it for writing more than [`ScriptSpec::keep_stdout`] on standard output.
    StdoutTooLarge,
    /// Pandra stopped it because the run was cancelled.
    Interrupted,
}

/// How a script ended and the standard output it kept.
#[derive(Debug, PartialEq, Eq)]
pub struct ScriptRun {
    /// How it ended.
    pub end: ScriptEnd,
    /// Its standard output, decoded lossily, without its trailing newlines, when
    /// [`ScriptSpec::keep_stdout`] asked for it; only what was read before a stop, when Pandra
    /// stopped it.
    pub stdout: Option<String>,
}

/// Runs the script of `spec` as `bash --noprofile --norc -e -o pipefail -c SCRIPT`, with an empty
/// standard input, in a process group of its own, and passes each line of its standard output and
/// standard error to `on_line` in the order they are read.
///
/// A line is what precedes a `\n`, or what is left when a stream or the run ends; an unfinished line
/// longer than 64 KiB is passed on in parts of at most 64 KiB, cut before a character that would
/// not fit. Lines are decoded lossily.
///
/// A cancel, or standard output past [`ScriptSpec::keep_stdout`], stops the script: its process
/// group gets SIGTERM, then SIGKILL once bash is reaped and its output has ended or once
/// [`ScriptSpec::term_grace`] has passed, whichever comes first. A cancel before the start starts
/// nothing. Once bash has ended by itself, its output is read until it ends or until
/// [`ScriptSpec::drain`] has passed, when the group gets SIGKILL; a process that closed its output
/// before bash ended keeps running.
///
/// # Errors
///
/// [`BackendError::Spawn`] when bash cannot be started, and [`BackendError::Io`] when its output
/// cannot be read or it cannot be waited for. The process group is killed when the run fails or
/// is dropped before it ended.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub async fn run_script(
    spec: &ScriptSpec,
    cancel: &CancelToken,
    on_line: impl FnMut(String) + Send,
) -> Result<ScriptRun, BackendError> {
    let program = ProgramSpec {
        program: spec.program.clone(),
        args: ["--noprofile", "--norc", "-e", "-o", "pipefail", "-c", "--"]
            .into_iter()
            .map(OsString::from)
            .chain([OsString::from(&spec.script)])
            .collect(),
        stdin: None,
        stderr: StderrTo::Lines,
        dir: spec.dir.clone(),
        env: spec.env.clone(),
        keep_stdout: spec.keep_stdout,
        term_grace: spec.term_grace,
        drain: spec.drain,
    };
    let run = run_program(&program, cancel, on_line).await?;
    Ok(ScriptRun {
        end: run.end,
        stdout: run.stdout.map(|bytes| {
            let mut text = String::from_utf8_lossy(&bytes).into_owned();
            text.truncate(text.trim_end_matches('\n').len());
            text
        }),
    })
}

/// Runs the program of `spec` with its arguments in a process group of its own, writes
/// [`ProgramSpec::stdin`] to its standard input and closes it, and passes each line of its standard
/// output, and of its standard error when [`ProgramSpec::stderr`] is [`StderrTo::Lines`], to
/// `on_line` in the order they are read.
///
/// Lines, the stop, and the drain are as [`run_script`] describes them. Standard output past
/// [`ProgramSpec::keep_stdout`] stops the program, and the kept bytes are then exactly the first
/// `keep_stdout` bytes it wrote. A program that ends, or is stopped, before it has read all of its
/// standard input gets no more of it.
///
/// # Errors
///
/// [`BackendError::Spawn`] when the program cannot be started, and [`BackendError::Io`] when its
/// output cannot be read, its standard input cannot be written for a reason other than the program
/// having closed it, or it cannot be waited for. The process group is killed when the run fails or
/// is dropped before it ended.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub async fn run_program(
    spec: &ProgramSpec,
    cancel: &CancelToken,
    mut on_line: impl FnMut(String) + Send,
) -> Result<ProgramRun, BackendError> {
    let mut kept = spec.keep_stdout.map(|limit| (limit, Vec::new()));
    if cancel.is_cancelled() {
        return Ok(ProgramRun {
            end: ScriptEnd::Interrupted,
            stdout: spec.keep_stdout.map(|_| Vec::new()),
        });
    }
    let mut child = spawn(spec)?;
    // Read once while the program is surely unreaped; the group outlives it while any process of
    // it runs, so the signals below reach what it left.
    let mut group = Group(child.id().and_then(process_id));
    let mut out = Stream::new(child.stdout.take());
    let mut err = Stream::new(child.stderr.take());
    let mut input = Input::new(child.stdin.take(), spec.stdin.as_deref());
    let mut status = None;
    let mut stop = None;
    // The end of the stop's grace, or of the drain once the program has ended; output does not
    // move it.
    let mut deadline = None;
    let finished = loop {
        if status.is_some() && out.ended() && err.ended() {
            break true;
        }
        let requested = tokio::select! {
            read = out.read(), if !out.ended() => {
                let chunk = read.map_err(io_error("read the program's output"))?;
                let too_large = stop.is_none() && !keep(&mut kept, chunk);
                out.split(&mut on_line);
                too_large.then_some(ScriptEnd::StdoutTooLarge)
            }
            read = err.read(), if !err.ended() => {
                read.map_err(io_error("read the program's output"))?;
                err.split(&mut on_line);
                None
            }
            written = input.write(), if !input.ended() => {
                written.map_err(io_error("write the program's input"))?;
                None
            }
            waited = child.wait(), if status.is_none() => {
                status = Some(waited.map_err(io_error("wait for the program"))?);
                if stop.is_none() {
                    deadline = Some(Instant::now() + spec.drain);
                }
                None
            }
            () = cancel.cancelled(), if stop.is_none() => Some(ScriptEnd::Interrupted),
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                out.flush(&mut on_line);
                err.flush(&mut on_line);
                break false;
            }
        };
        // Only a program not stopped yet asks for a stop.
        if let Some(end) = requested {
            stop = Some(end);
            input.close();
            group.signal(Signal::TERM);
            deadline = Some(Instant::now() + spec.term_grace);
        }
    };
    input.close();
    // What a stopped program left, or a process still holding its output after the drain, goes
    // with the group, as a container's processes go when its main process ends.
    if stop.is_some() || !finished {
        group.signal(Signal::KILL);
    }
    group.0 = None;
    if status.is_none() {
        // Only a stop gets here, and the program may have left its group: it gets SIGKILL itself.
        child.start_kill().ok();
    }
    let status = match status {
        Some(status) => status,
        None => child
            .wait()
            .await
            .map_err(io_error("wait for the program"))?,
    };
    let end = stop.unwrap_or_else(|| {
        ScriptEnd::Exited(match ExitStatus::from_std(status) {
            ExitStatus::Code(code) => code,
            ExitStatus::Signal(signal) => SIGNAL_STATUS_BASE + signal,
        })
    });
    Ok(ProgramRun {
        end,
        stdout: kept.map(|(_, bytes)| bytes),
    })
}

/// Starts the program of `spec` in a process group of its own.
fn spawn(spec: &ProgramSpec) -> Result<Child, BackendError> {
    Command::new(&spec.program)
        .args(&spec.args)
        .current_dir(&spec.dir)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(match spec.stderr {
            StderrTo::Lines => Stdio::piped(),
            StderrTo::Inherit => Stdio::inherit(),
        })
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| BackendError::Spawn {
            program: spec.program.clone(),
            source,
        })
}

/// Adds `chunk` to the kept stdout and returns whether it fit within its limit; of a chunk that
/// does not fit, the bytes up to the limit are kept. Nothing is kept or limited when no stdout is
/// kept.
fn keep(kept: &mut Option<(usize, Vec<u8>)>, chunk: &[u8]) -> bool {
    let Some((limit, kept)) = kept else {
        return true;
    };
    let room = *limit - kept.len();
    kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
    chunk.len() <= room
}

/// The program's standard input and what is left to write to it.
struct Input<'a> {
    /// The pipe, `None` once everything was written or the program closed it.
    pipe: Option<ChildStdin>,
    /// What is left to write.
    rest: &'a [u8],
}

impl<'a> Input<'a> {
    fn new(pipe: Option<ChildStdin>, bytes: Option<&'a [u8]>) -> Self {
        let mut input = Self {
            pipe,
            rest: bytes.unwrap_or_default(),
        };
        if input.rest.is_empty() {
            input.close();
        }
        input
    }

    fn ended(&self) -> bool {
        self.pipe.is_none()
    }

    /// Writes what the pipe takes, and closes it once everything is written; a program that
    /// closed its input ends the writing without an error. Dropping the future before it
    /// completes writes nothing.
    async fn write(&mut self) -> std::io::Result<()> {
        let pipe = self.pipe.as_mut().expect("written only while not ended");
        match pipe.write(self.rest).await {
            Ok(written) => self.rest = &self.rest[written..],
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => self.rest = &[],
            Err(error) => return Err(error),
        }
        if self.rest.is_empty() {
            self.close();
        }
        Ok(())
    }

    fn close(&mut self) {
        self.pipe = None;
    }
}

/// The program's process group, killed when the run fails or is dropped before it ended, also when
/// the program was reaped already and a process it left still runs.
struct Group(Option<Pid>);

impl Group {
    /// Sends `signal` to the group; a group that is gone already is no error.
    fn signal(&self, signal: Signal) {
        if let Some(group) = self.0 {
            let _ = kill_process_group(group, signal);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}

/// One of the program's output streams, with the line it has not finished yet.
struct Stream<R> {
    /// The pipe, `None` once it has ended.
    reader: Option<R>,
    /// What the last read took.
    chunk: Vec<u8>,
    /// The bytes since the last line passed on.
    pending: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Stream<R> {
    fn new(reader: Option<R>) -> Self {
        Self {
            reader,
            chunk: Vec::with_capacity(READ_CHUNK),
            pending: Vec::new(),
        }
    }

    fn ended(&self) -> bool {
        self.reader.is_none()
    }

    /// Reads what the pipe holds and returns it; at the end of the pipe, returns nothing and ends
    /// the stream. Dropping the future before it completes loses nothing.
    async fn read(&mut self) -> std::io::Result<&[u8]> {
        self.chunk.clear();
        let reader = self.reader.as_mut().expect("read only while not ended");
        if reader.read_buf(&mut self.chunk).await? == 0 {
            self.reader = None;
        }
        Ok(&self.chunk)
    }

    /// Adds the last read to the unfinished line and passes on every line it completes; at the
    /// end of the stream, passes on what is left too.
    fn split(&mut self, on_line: &mut impl FnMut(String)) {
        // What was pending before this read holds no newline, so only the new bytes are searched.
        let mut scanned = self.pending.len();
        self.pending.extend_from_slice(&self.chunk);
        let mut start = 0;
        loop {
            let rest = &self.pending[start..];
            // A line of the limit and its newline pass whole; a longer one is cut first.
            let window = &rest[..rest.len().min(MAX_LINE_BYTES + 1)];
            let from = (scanned - start).min(window.len());
            if let Some(newline) = window[from..].iter().position(|&byte| byte == b'\n') {
                let newline = from + newline;
                on_line(String::from_utf8_lossy(&rest[..newline]).into_owned());
                start += newline + 1;
            } else if rest.len() > MAX_LINE_BYTES {
                let cut = line_cut(rest);
                on_line(String::from_utf8_lossy(&rest[..cut]).into_owned());
                start += cut;
            } else {
                break;
            }
            scanned = scanned.max(start);
        }
        self.pending.drain(..start);
        if self.ended() {
            self.flush(on_line);
        }
    }

    /// Passes on the unfinished line, if any: the stream ended, or the run ends without it.
    fn flush(&mut self, on_line: &mut impl FnMut(String)) {
        if !self.pending.is_empty() {
            on_line(String::from_utf8_lossy(&self.pending).into_owned());
            self.pending.clear();
        }
    }
}

/// Where a line longer than [`MAX_LINE_BYTES`] is cut: at the limit, or before a character that
/// begins in the last bytes before it and does not end by it. Bytes that begin no character are
/// cut at the limit as they are, so the cut always moves on.
///
/// # Panics
///
/// When `line` is not longer than [`MAX_LINE_BYTES`].
pub fn line_cut(line: &[u8]) -> usize {
    (MAX_LINE_BYTES - MAX_CHAR_TAIL..MAX_LINE_BYTES)
        .rev()
        .find(|&at| !is_continuation(line[at]))
        .filter(|&at| at + encoded_len(line[at]) > MAX_LINE_BYTES)
        .unwrap_or(MAX_LINE_BYTES)
}

/// Whether `byte` continues a character rather than beginning one (`0b10xx_xxxx`).
fn is_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

/// How many bytes the character that `first` begins takes; one for a byte that begins none.
fn encoded_len(first: u8) -> usize {
    match first.leading_ones() {
        2 => 2,
        3 => 3,
        4 => 4,
        _ => 1,
    }
}
