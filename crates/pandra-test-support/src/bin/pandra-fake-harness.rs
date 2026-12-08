//! A stand-in for a harness that plays a scenario file line by line, so end-to-end tests of runs
//! need no real harness.
//!
//! Installed under a harness's program name in a directory (`claude`), it reads
//! `<name>.scenario.json` beside itself and appends what it receives to `<name>.record.jsonl`.
//! `--version` prints the scenario's version; the argument that starts that harness's
//! conversation (`-p` for `claude`, `--mode` for `pi`) plays its steps. Started with
//! `--remote unix://PATH`, as Codex's TUI attaches to its app server, it plays the steps of the
//! scenario's `Attached` step over a WebSocket on that socket instead of its standard streams. It
//! waits only for input, signals, files, or the steps' ends, and a wait that no input ends fails
//! once nobody reads its standard output, as when its test was killed. A failed `Expect` or any
//! other trouble exits 97 with the reason on standard error, so a test that sent the wrong thing
//! fails loudly.

use std::collections::BTreeMap;
mod fake_program;

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pandra_test_support::{
    Branch, Invocation, RECORD_SUFFIX, Record, SCENARIO_SUFFIX, Scenario, Step, SubstitutionError,
    Substitutions, matches,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Signal, getpgid, getpid, getsid, kill_process};
use serde_json::Value;
use tokio::signal::unix::{self, SignalKind, signal};

/// The exit status of a run that went wrong, whatever the reason.
const FAILURE_STATUS: i32 = 97;

/// How long `KillSelf` waits for the signal it sent itself to end it.
const KILL_SELF_WAIT: Duration = Duration::from_secs(5);

/// How often a wait looks for what it waits for: short, so a test that writes a file goes on at
/// once, and long enough that the wait costs no noticeable CPU.
const WAIT_POLL: Duration = Duration::from_millis(5);

fn main() {
    // reqwest is built without a TLS provider of its own; `Fetch` uses ring, as Pandra does.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let status = match start() {
        Ok(status) => status,
        Err(reason) => {
            let _ = writeln!(io::stderr(), "pandra-fake-harness: {reason}");
            FAILURE_STATUS
        }
    };
    std::process::exit(status);
}

/// Everything the steps need to know about this process.
/// The variable that names the directory of the files the fake harness names relative to its own,
/// in place of its own directory, which a VM's guest sees read only.
const FAKE_HARNESS_DIR: &str = "FAKE_HARNESS_DIR";

struct Program {
    /// Where the scenario, the record, and acknowledgements are: the directory of the executable,
    /// or the one `FAKE_HARNESS_DIR` names.
    dir: PathBuf,
    /// The executable's file name, which names the scenario and record files.
    name: String,
    argv: Vec<String>,
    env: BTreeMap<String, String>,
    pid: i32,
}

fn start() -> Result<i32, String> {
    let exe = fake_program::executable()?;
    let dir = exe.parent().ok_or("the executable has no directory")?;
    let name = exe
        .file_name()
        .ok_or("the executable has no name")?
        .to_string_lossy()
        .into_owned();
    let env = fake_program::environment();
    // A guest sees the executable's directory read only, so the files go where the variable says.
    let (dir, scenario) = match env.get(FAKE_HARNESS_DIR) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            let scenario = dir.join(format!("{name}{SCENARIO_SUFFIX}"));
            (dir, scenario)
        }
        None => (
            dir.to_path_buf(),
            fake_program::beside(&exe, SCENARIO_SUFFIX),
        ),
    };
    let scenario: Scenario = fake_program::read_scenario(&scenario)?;
    let program = Program {
        dir,
        argv: fake_program::arguments(),
        env,
        pid: getpid().as_raw_pid(),
        name,
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("start the runtime: {e}"))?;
    // Caught before the start is recorded, so a stop sent once a test sees the harness start, or
    // once a marker file appears, is caught instead of killing the harness.
    let _entered = runtime.enter();
    let steps = steps_of(&program.argv, &scenario)?;
    let interrupts = if waits_for_signal(steps) {
        Some((
            signal(SignalKind::terminate()).map_err(|e| e.to_string())?,
            signal(SignalKind::interrupt()).map_err(|e| e.to_string())?,
        ))
    } else {
        None
    };
    program.record(&Record::Start(program.invocation()?))?;
    if program.argv.iter().any(|arg| arg == "--version") {
        writeln!(io::stdout(), "{}", scenario.version).map_err(|e| e.to_string())?;
        return Ok(0);
    }
    let invocations = conversation_arguments(&program.name)?;
    let login_args = sign_in_arguments(&program.name);
    let signs_in = program.argv.get(1..).is_some_and(|args| {
        // `agy` signs in when it starts with no arguments at all.
        if login_args.is_empty() {
            args.is_empty()
        } else {
            args.starts_with(&login_args)
        }
    });
    if !signs_in
        && !program
            .argv
            .iter()
            .any(|arg| starts_conversation(invocations, arg))
    {
        return Err(format!(
            "only --version, {}, and {} are supported as {}",
            login_args.join(" "),
            invocations.join(" or "),
            program.name
        ));
    }
    runtime.block_on(play(&program, steps, interrupts))
}

/// The arguments, one of which starts a conversation of the harness the fake is installed as, by
/// its program name.
fn conversation_arguments(name: &str) -> Result<&'static [&'static str], String> {
    match name {
        // A headless run, or a TUI, which every launch gives its setting sources.
        "claude" => Ok(&["-p", "--setting-sources"]),
        // The app server, or the TUI that attaches to it.
        "codex" => Ok(&["app-server", "--remote"]),
        // Every launch, a headless run's and a TUI's, names its session directory.
        "pi" => Ok(&["--session-dir"]),
        // A headless or ACP run's `agy acp`, or a TUI and its effort query, which name their
        // `--gemini_dir=` only.
        "agy" => Ok(&["acp", "--gemini_dir="]),
        other => Err(format!("no harness is installed as {other}")),
    }
}

/// The arguments after the program that start the sign-in of the harness the fake is installed
/// as, which plays the scenario as a conversation does.
fn sign_in_arguments(name: &str) -> Vec<String> {
    let args: &[&str] = match name {
        "codex" => &["login"],
        "agy" => &[],
        _ => &["auth", "login"],
    };
    args.iter().map(|&arg| arg.to_owned()).collect()
}

/// Whether `arg` is one of `invocations`, or starts with one that ends with `=`.
fn starts_conversation(invocations: &[&str], arg: &str) -> bool {
    invocations
        .iter()
        .any(|wanted| arg == *wanted || (wanted.ends_with('=') && arg.starts_with(wanted)))
}

impl Program {
    fn invocation(&self) -> Result<Invocation, String> {
        Ok(Invocation {
            argv: self.argv.clone(),
            cwd: std::env::current_dir().map_err(|e| format!("find the working directory: {e}"))?,
            env: self.env.clone(),
            stdin: Vec::new(),
            pgid: getpgid(None).map_err(|e| e.to_string())?.as_raw_pid(),
            sid: getsid(None).map_err(|e| e.to_string())?.as_raw_pid(),
            has_tty: File::open("/dev/tty").is_ok(),
            pid: self.pid,
        })
    }

    /// The next line of `channel`, recorded, or `None` at the end of the input.
    fn read_recorded(&self, channel: &mut Channel<'_>) -> Result<Option<String>, String> {
        let line = channel.read()?;
        if let Some(line) = &line {
            self.record(&Record::Stdin {
                pid: self.pid,
                line: line.clone(),
            })?;
        }
        Ok(line)
    }

    /// Appends one line to the record file, in a single write so lines never interleave.
    fn record(&self, record: &Record) -> Result<(), String> {
        let path = self.dir.join(format!("{}{RECORD_SUFFIX}", self.name));
        fake_program::append_record(&path, record, "append to")
    }
}

/// Waits until `done` holds, looking every [`WAIT_POLL`], and fails once nobody reads standard
/// output any more: a run's harness lies outside its test's process group, so when the test is
/// killed this is what ends a wait for a file, an input, or a signal that never comes. An
/// attached client's connection is not watched, since it may end while the client waits to be
/// stopped.
async fn wait_until(mut done: impl FnMut() -> Result<bool, String>) -> Result<(), String> {
    while !done()? {
        if output_closed() {
            return Err("nobody reads standard output any more".to_owned());
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
    Ok(())
}

/// Whether standard output's other end is closed, so nothing the program writes is read.
fn output_closed() -> bool {
    let mut fds = [PollFd::from_borrowed_fd(
        rustix::stdio::stdout(),
        PollFlags::OUT,
    )];
    poll(&mut fds, Some(&Timespec::default())).is_ok()
        && fds[0].revents().intersects(PollFlags::ERR | PollFlags::HUP)
}

/// Waits until at least `bytes` of standard input wait unread, then creates `ack`, for a
/// `WaitUnread` step.
async fn wait_unread(bytes: u64, ack: &Path) -> Result<(), String> {
    wait_until(|| {
        let unread = rustix::io::ioctl_fionread(io::stdin())
            .map_err(|e| format!("count the unread input: {e}"))?;
        Ok(unread >= bytes)
    })
    .await?;
    File::create(ack).map_err(|e| format!("create {}: {e}", ack.display()))?;
    Ok(())
}

/// Waits for SIGTERM or SIGINT through `interrupts`, the handlers installed at the start, for a
/// `WaitSignal` step.
async fn wait_signal(interrupts: Option<&mut (unix::Signal, unix::Signal)>) -> Result<(), String> {
    let (term, int) = interrupts.ok_or("WaitSignal without its handlers")?;
    tokio::select! {
        _ = term.recv() => Ok(()),
        _ = int.recv() => Ok(()),
        gone = wait_until(|| Ok(false)) => gone,
    }
}

/// Reads a line and writes its length in bytes to `ack`, renamed into place, so a test that sees
/// the file reads the whole count.
fn count_line(channel: &mut Channel<'_>, ack: &Path) -> Result<(), String> {
    let line = channel
        .read()?
        .ok_or("input closed while counting a line")?;
    let partial = ack.with_extension("partial");
    write_file(&partial, &line.len().to_string())?;
    fs::rename(&partial, ack).map_err(|e| format!("rename {}: {e}", partial.display()))
}

/// Runs `steps`; the status is the `Exit` step's, or 0 when the steps end. `interrupts` are the
/// SIGTERM and SIGINT handlers a `WaitSignal` waits on.
async fn play(
    program: &Program,
    steps: &[Step],
    mut interrupts: Option<(unix::Signal, unix::Signal)>,
) -> Result<i32, String> {
    let mut channel = channel_of(&program.argv)?;
    let mut substitutions = Substitutions::new(program.argv.clone(), program.env.clone());
    // Held so the handler that ignores SIGTERM stays installed.
    let mut ignored = Vec::new();

    // The steps still to play, the next one last, so a `Choose` puts its branch in its place.
    let mut pending: Vec<&Step> = steps.iter().rev().collect();
    while let Some(step) = pending.pop() {
        match step {
            Step::Expect { pattern, bind, ack } => {
                expect(
                    program,
                    &mut channel,
                    &mut substitutions,
                    pattern,
                    bind,
                    ack.as_deref(),
                )?;
            }
            Step::Emit(value) => {
                let value = substitutions.expand_value(value)?;
                channel.send(&value.to_string())?;
            }
            Step::EmitRaw(text) => {
                channel.send(&substitutions.expand(text)?)?;
            }
            Step::EmitFile(name) => {
                let path = program.dir.join(name);
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("read {}: {e}", path.display()))?;
                channel.send(&text)?;
            }
            Step::Stderr(text) => {
                let text = substitutions.expand(text)?;
                writeln!(io::stderr(), "{text}").map_err(|e| e.to_string())?;
            }
            Step::WriteFile { path, contents } => {
                let path = PathBuf::from(substitutions.expand(path)?);
                write_file(&path, &substitutions.expand(contents)?)?;
            }
            Step::CreateDir(path) => {
                let path = substitutions.expand(path)?;
                fs::create_dir_all(&path).map_err(|e| format!("create {path}: {e}"))?;
            }
            Step::AppendFile { path, text } => {
                append_file(
                    Path::new(&substitutions.expand(path)?),
                    &substitutions.expand(text)?,
                )?;
            }
            Step::SpawnInGroup { command } => spawn_in_group(command)?,
            Step::IgnoreTerm => {
                ignored.push(signal(SignalKind::terminate()).map_err(|e| e.to_string())?);
            }
            Step::CloseStdout => {
                let null = File::open("/dev/null").map_err(|e| format!("open /dev/null: {e}"))?;
                rustix::stdio::dup2_stdout(&null).map_err(|e| format!("close the output: {e}"))?;
            }
            Step::CloseStdin => {
                let null = File::open("/dev/null").map_err(|e| format!("open /dev/null: {e}"))?;
                rustix::stdio::dup2_stdin(&null).map_err(|e| format!("close the input: {e}"))?;
            }
            Step::WaitEof => while program.read_recorded(&mut channel)?.is_some() {},
            Step::WaitFile(name) => wait_until(|| Ok(program.dir.join(name).exists())).await?,
            Step::WaitUnread { bytes, ack } => wait_unread(*bytes, &program.dir.join(ack)).await?,
            Step::CountLine { ack } => count_line(&mut channel, &program.dir.join(ack))?,
            Step::WaitSignal => wait_signal(interrupts.as_mut()).await?,
            Step::Pause { millis } => tokio::time::sleep(Duration::from_millis(*millis)).await,
            Step::Fetch {
                url,
                headers,
                record,
            } => fetch_step(program, &substitutions, url, headers, record).await?,
            Step::RecordFile { arg, to } => record_file(program, &substitutions, arg, to)?,
            Step::StartMcpServer { server } => start_mcp_server(program, &substitutions, server)?,
            // A server's invocation skips the client's steps, and a client plays only its own.
            Step::Attached(_) | Step::Printed(_) => {}
            Step::Choose { branches } => {
                let branch = choose(program, &mut channel, branches)?;
                pending.extend(branch.steps.iter().rev());
            }
            Step::Exit(status) => return Ok(*status),
            Step::KillSelf(number) => {
                let signal = Signal::from_named_raw(*number).ok_or("KillSelf names no signal")?;
                // Rust's runtime handles SIGSEGV and SIGBUS, and on a signal that is not a stack
                // overflow it restores the default action and returns, so the second one ends us.
                for _ in 0..2 {
                    kill_process(getpid(), signal)
                        .map_err(|e| format!("send signal {number}: {e}"))?;
                }
                // A signal sent to the process may reach another of the runtime's threads after
                // `kill` returns, so the program waits for it, up to a bound, before it gives up.
                std::thread::sleep(KILL_SELF_WAIT);
                return Err(format!("signal {number} did not end the process"));
            }
        }
    }
    Ok(0)
}

/// The `SpawnInGroup` step: starts `command` in the harness's process group with closed streams.
fn spawn_in_group(command: &[String]) -> Result<(), String> {
    let (program_name, args) = command.split_first().ok_or("SpawnInGroup has no command")?;
    Command::new(program_name)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start {program_name}: {e}"))?;
    Ok(())
}

/// The `RecordFile` step: copies the file that `arg` names, a flag or a template, to `to`.
fn record_file(
    program: &Program,
    substitutions: &Substitutions,
    arg: &str,
    to: &str,
) -> Result<(), String> {
    let template = if arg.contains("${") {
        arg.to_owned()
    } else {
        format!("${{arg:{arg}}}")
    };
    let file = substitutions.expand(&template)?;
    // Renamed into place, so a test that sees the copy while the run lives reads it whole.
    let copy = program.dir.join(to);
    let partial = copy.with_extension("partial");
    fs::copy(&file, &partial).map_err(|e| format!("copy {file}: {e}"))?;
    fs::rename(&partial, &copy).map_err(|e| format!("rename {}: {e}", partial.display()))?;
    Ok(())
}

/// The `StartMcpServer` step: starts the stdio server `server` of the `--mcp-config` file as
/// Claude Code starts one, and waits for it.
fn start_mcp_server(
    program: &Program,
    substitutions: &Substitutions,
    server: &str,
) -> Result<(), String> {
    let file = substitutions.expand("${arg:--mcp-config}")?;
    let config: Value =
        serde_json::from_slice(&fs::read(&file).map_err(|e| format!("read {file}: {e}"))?)
            .map_err(|e| format!("parse {file}: {e}"))?;
    let entry = &config["mcpServers"][server];
    let command = entry["command"]
        .as_str()
        .ok_or(format!("{file} has no command for the server {server}"))?;
    // Claude Code's `${NAME}`, from the harness's own environment.
    let expand = |text: &str| -> Result<String, String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after
                .find('}')
                .ok_or(format!("an unclosed ${{ in {text}"))?;
            let name = &after[..end];
            let value = program
                .env
                .get(name)
                .ok_or(format!("the harness has no variable {name} for {server}"))?;
            out.push_str(value);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    };
    let args = entry["args"]
        .as_array()
        .map(|args| {
            args.iter()
                .map(|arg| expand(arg.as_str().unwrap_or_default()))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let mut child = Command::new(command);
    child.args(&args).env_clear();
    for name in ["PATH", "HOME"] {
        if let Some(value) = program.env.get(name) {
            child.env(name, value);
        }
    }
    if let Some(env) = entry["env"].as_object() {
        for (name, value) in env {
            child.env(name, expand(value.as_str().unwrap_or_default())?);
        }
    }
    let status = child
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("start {command}: {e}"))?;
    if !status.success() {
        return Err(format!(
            "the server {server} ({command}) ended with {status}"
        ));
    }
    Ok(())
}

/// The `Fetch` step: fills in its URL and headers, fetches, and writes the outcome to `record`.
async fn fetch_step(
    program: &Program,
    substitutions: &Substitutions,
    url: &str,
    headers: &BTreeMap<String, String>,
    record: &str,
) -> Result<(), String> {
    let url = substitutions.expand(url)?;
    let headers = headers
        .iter()
        .map(|(name, value)| Ok((name.clone(), substitutions.expand(value)?)))
        .collect::<Result<Vec<_>, SubstitutionError>>()?;
    let outcome = fetch(program, &url, &headers).await;
    write_file(&program.dir.join(record), &outcome.to_string())
}

/// GETs `url` with `headers`, as an HTTP client in a harness does: proxies from the environment,
/// and the certificate authorities of `SSL_CERT_FILE`. Failures are part of the outcome.
async fn fetch(program: &Program, url: &str, headers: &[(String, String)]) -> Value {
    let outcome = async {
        let mut builder = reqwest::Client::builder();
        if let Some(bundle) = program.env.get("SSL_CERT_FILE") {
            let pem = fs::read(bundle).map_err(|e| format!("read {bundle}: {e}"))?;
            let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| e.to_string())?;
            builder = builder.tls_certs_only(certs);
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        let mut request = client.get(url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|e| format!("{e:?}"))?;
        let status = response.status().as_u16();
        let body = response.text().await.map_err(|e| e.to_string())?;
        Ok::<_, String>((status, body))
    }
    .await;
    match outcome {
        Ok((status, body)) => serde_json::json!({ "status": status, "body": body, "error": null }),
        Err(error) => serde_json::json!({ "status": null, "body": null, "error": error }),
    }
}

/// The steps this invocation plays: an attached client's own, a print-mode invocation's own when
/// the scenario has them, or the whole scenario.
fn steps_of<'a>(argv: &[String], scenario: &'a Scenario) -> Result<&'a [Step], String> {
    if remote_socket(argv)?.is_none() {
        let printed = argv.iter().any(|arg| arg == "-p").then(|| {
            scenario.steps.iter().find_map(|step| match step {
                Step::Printed(steps) => Some(steps.as_slice()),
                _ => None,
            })
        });
        return Ok(printed.flatten().unwrap_or(&scenario.steps));
    }
    scenario
        .steps
        .iter()
        .find_map(|step| match step {
            Step::Attached(steps) => Some(steps.as_slice()),
            _ => None,
        })
        .ok_or_else(|| "an attached client, and the scenario has no Attached step".to_owned())
}

/// Where the steps' input and output go: an attached client's over the socket, everything
/// else's on the standard streams.
fn channel_of(argv: &[String]) -> Result<Channel<'static>, String> {
    Ok(match remote_socket(argv)? {
        Some(path) => Channel::Socket(Socket::connect(path)?),
        None => Channel::Stdio(io::stdin().lock()),
    })
}

/// The socket after `--remote unix://`, when the program was started as an attached client.
fn remote_socket(argv: &[String]) -> Result<Option<&str>, String> {
    let Some(at) = argv.iter().position(|arg| arg == "--remote") else {
        return Ok(None);
    };
    argv.get(at + 1)
        .and_then(|endpoint| endpoint.strip_prefix("unix://"))
        .map(Some)
        .ok_or_else(|| "--remote names no unix:// socket".to_owned())
}

/// The steps' input and output: the standard streams, or the WebSocket of an attached client.
enum Channel<'a> {
    Stdio(io::StdinLock<'a>),
    Socket(Socket),
}

impl Channel<'_> {
    /// The next line or message, or `None` at the end of the input.
    fn read(&mut self) -> Result<Option<String>, String> {
        match self {
            Channel::Stdio(stdin) => read_line(stdin),
            Channel::Socket(socket) => socket.read(),
        }
    }

    /// Sends one line or message.
    fn send(&mut self, text: &str) -> Result<(), String> {
        match self {
            Channel::Stdio(_) => emit(text),
            Channel::Socket(socket) => socket.send(text),
        }
    }
}

/// A WebSocket client over a Unix socket, as Codex's TUI attaches with `--remote unix://PATH`:
/// written here on its own, so a framing mistake in Pandra's server side shows.
struct Socket {
    stream: UnixStream,
    /// Bytes read and not yet framed.
    pending: Vec<u8>,
}

/// The mask of every frame the client sends; a server must unmask whatever the key.
const MASK: [u8; 4] = [0x5a, 0x1c, 0xe3, 0x07];

/// The key of the client's handshake, RFC 6455's example (section 1.3).
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

/// The accept value a server answers [`KEY`] with, which the RFC gives.
const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

impl Socket {
    /// Connects to `path` and completes the handshake Codex's client sends.
    fn connect(path: &str) -> Result<Self, String> {
        let mut stream =
            UnixStream::connect(path).map_err(|e| format!("connect to {path}: {e}"))?;
        let request = format!(
            "GET /rpc HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\nx-codex-app-server-compression: zstd-stream-v1\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| format!("send the handshake: {e}"))?;
        let mut socket = Socket {
            stream,
            pending: Vec::new(),
        };
        let end = loop {
            if let Some(at) = socket.pending.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            if !socket.fill()? {
                return Err("the server closed the connection during the handshake".to_owned());
            }
        };
        let head: Vec<u8> = socket.pending.drain(..end).collect();
        let head = String::from_utf8_lossy(&head);
        let accepted = head.starts_with("HTTP/1.1 101 ")
            && head.lines().any(|line| {
                line.split_once(':').is_some_and(|(name, value)| {
                    name.eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == ACCEPT
                })
            });
        if !accepted {
            return Err(format!("the handshake was refused: {head}"));
        }
        Ok(socket)
    }

    /// Reads more bytes; `false` at the end of the stream.
    fn fill(&mut self) -> Result<bool, String> {
        let mut chunk = [0; 8 * 1024];
        let read = self
            .stream
            .read(&mut chunk)
            .map_err(|e| format!("read the socket: {e}"))?;
        self.pending.extend_from_slice(&chunk[..read]);
        Ok(read > 0)
    }

    /// The next text message, or `None` when the server closed the connection. Pandra sends
    /// each message as one text frame and never pings, so anything else is an error.
    fn read(&mut self) -> Result<Option<String>, String> {
        match self.frame()? {
            None | Some((_, 0x8, _)) => Ok(None),
            Some((true, 0x1, payload)) => String::from_utf8(payload)
                .map(Some)
                .map_err(|e| format!("a message that is not UTF-8: {e}")),
            Some((fin, opcode, _)) => Err(format!(
                "a frame from the server that is neither a whole text message nor a close (FIN {fin}, opcode {opcode:#x})"
            )),
        }
    }

    /// The next whole frame from the server, which sends them unmasked.
    fn frame(&mut self) -> Result<Option<(bool, u8, Vec<u8>)>, String> {
        loop {
            if let Some((len, start)) = self.frame_len()?
                && self.pending.len() >= start + len
            {
                let frame: Vec<u8> = self.pending.drain(..start + len).collect();
                return Ok(Some((
                    frame[0] & 0x80 != 0,
                    frame[0] & 0x0F,
                    frame[start..].to_vec(),
                )));
            }
            if !self.fill()? {
                return Ok(None);
            }
        }
    }

    /// The payload length and where the payload starts, once the header is in.
    fn frame_len(&self) -> Result<Option<(usize, usize)>, String> {
        let Some(&second) = self.pending.get(1) else {
            return Ok(None);
        };
        if second & 0x80 != 0 {
            return Err("a masked frame from the server".to_owned());
        }
        // The fake reads only the short replies its scenarios expect.
        let short = second & 0x7F;
        if short > 125 {
            return Err("a frame from the server longer than the fake reads".to_owned());
        }
        Ok(Some((usize::from(short), 2)))
    }

    /// Sends `text` as one masked text frame.
    fn send(&mut self, text: &str) -> Result<(), String> {
        self.write_frame(0x81, text.as_bytes())
    }

    /// Writes one masked frame with the first byte `first`.
    fn write_frame(&mut self, first: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = vec![first];
        match payload.len() {
            short @ 0..=125 => frame.push(0x80 | u8::try_from(short).expect("short")),
            medium @ 126..=0xFFFF => {
                frame.push(0x80 | 0x7E);
                frame.extend_from_slice(&u16::try_from(medium).expect("medium").to_be_bytes());
            }
            long => {
                frame.push(0x80 | 0x7F);
                frame.extend_from_slice(&u64::try_from(long).expect("long").to_be_bytes());
            }
        }
        frame.extend_from_slice(&MASK);
        let start = frame.len();
        frame.extend_from_slice(payload);
        mask(&mut frame[start..]);
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("write the socket: {e}"))
    }
}

/// Masks `payload` in place with [`MASK`], eight bytes at a time: byte by byte, a debug build
/// takes a third of a second for a 16 MiB message.
fn mask(payload: &mut [u8]) {
    let half = u64::from(u32::from_ne_bytes(MASK));
    let word = half << 32 | half;
    let (words, rest) = payload.as_chunks_mut::<8>();
    for chunk in words {
        *chunk = (u64::from_ne_bytes(*chunk) ^ word).to_ne_bytes();
    }
    // The rest starts at a multiple of eight, so at the mask's first byte.
    for (byte, mask) in rest.iter_mut().zip(MASK.iter().cycle()) {
        *byte ^= mask;
    }
}

/// A client that is done closes the connection first, as Codex's TUI does when it quits.
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self.write_frame(0x88, &[]);
    }
}

/// Reads one line, checks it against `pattern`, binds its names, and creates the `ack` file.
fn expect(
    program: &Program,
    channel: &mut Channel<'_>,
    substitutions: &mut Substitutions,
    pattern: &Value,
    bind: &BTreeMap<String, String>,
    ack: Option<&str>,
) -> Result<(), String> {
    let line = program
        .read_recorded(channel)?
        .ok_or_else(|| format!("input closed while expecting {pattern}"))?;
    let parsed: Value = serde_json::from_str(&line)
        .map_err(|e| format!("expected {pattern}, read a line that is not JSON ({e}): {line}"))?;
    let pattern = substitutions.expand_value(pattern)?;
    if !matches(&pattern, &parsed) {
        return Err(format!("expected {pattern}, read {line}"));
    }
    substitutions.bind_line(bind, &parsed)?;
    if let Some(ack) = ack {
        let ack = program.dir.join(substitutions.expand(ack)?);
        File::create(&ack).map_err(|e| format!("create {}: {e}", ack.display()))?;
    }
    Ok(())
}

/// Whether a step, a `Choose` branch's included, waits for a signal.
fn waits_for_signal(steps: &[Step]) -> bool {
    steps.iter().any(|step| match step {
        Step::WaitSignal => true,
        Step::Choose { branches } => branches
            .iter()
            .any(|branch| waits_for_signal(&branch.steps)),
        _ => false,
    })
}

/// The `Choose` step: reads one line and returns the first branch whose text it has and whose
/// variables the environment has.
fn choose<'a>(
    program: &Program,
    channel: &mut Channel<'_>,
    branches: &'a [Branch],
) -> Result<&'a Branch, String> {
    let line = program
        .read_recorded(channel)?
        .ok_or("input closed while choosing a branch")?;
    let parsed: Value = serde_json::from_str(&line)
        .map_err(|e| format!("read a line that is not JSON ({e}) while choosing: {line}"))?;
    branches
        .iter()
        .find(|branch| {
            branch
                .contains
                .as_ref()
                .is_none_or(|text| has_text(&parsed, text))
                && branch.env.iter().all(|(name, text)| {
                    program
                        .env
                        .get(name)
                        .is_some_and(|value| value.contains(text.as_str()))
                })
        })
        .ok_or_else(|| format!("no branch matches {line}"))
}

/// Whether a string anywhere in `value` contains `text`.
fn has_text(value: &Value, text: &str) -> bool {
    match value {
        Value::String(string) => string.contains(text),
        Value::Array(items) => items.iter().any(|item| has_text(item, text)),
        Value::Object(members) => members.values().any(|member| has_text(member, text)),
        _ => false,
    }
}

/// The next line of standard input without its newline, or `None` at its end.
fn read_line(stdin: &mut impl io::BufRead) -> Result<Option<String>, String> {
    let mut line = String::new();
    let read = stdin
        .read_line(&mut line)
        .map_err(|e| format!("read input: {e}"))?;
    if read == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\n', '\r']).to_owned()))
}

/// Writes one line to standard output and flushes it, so the reader sees it before the next step.
fn emit(line: &str) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("write output: {e}"))
}

fn append_file(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    writeln!(file, "{text}").map_err(|e| format!("append to {}: {e}", path.display()))
}

fn write_file(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}
