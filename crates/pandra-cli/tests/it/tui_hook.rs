//! `pandra __tui-hook`: what each harness's hook input becomes on the control socket, the turns it
//! lets through without asking, and how it blocks: exit 2 with the reason on standard error and
//! nothing on standard output.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use pandra_protocol::{
    ControlRequest, ControlResponse, RequestEnvelope, ResponseEnvelope, SessionId, TuiSource,
    TuiTurn,
};
use serde_json::json;

use crate::common::{Sandbox, text};

/// The run the hooks report to.
const RUN: &str = "0123456789abcdef0123456789abcdef";

/// The session the scripted owner says a conversation is.
const SESSION: &str = "fedcba9876543210fedcba9876543210";

/// The most bytes of input the hook reads.
const MAX_INPUT: usize = 1024 * 1024;

/// A run's owner on a socket in the sandbox that answers every TUI request with `answer` and
/// passes each request on.
struct ScriptedOwner {
    path: PathBuf,
    requests: Receiver<ControlRequest>,
}

impl ScriptedOwner {
    fn start(dir: &Path, answer: ControlResponse) -> Self {
        let path = dir.join("owner.sock");
        let listener = UnixListener::bind(&path).expect("bind the owner's socket");
        let (sender, requests) = mpsc::channel();
        // Detached: it waits for connections until the test process ends.
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut writer = stream.try_clone().expect("clone the stream");
                let mut lines = BufReader::new(stream).lines();
                while let Some(Ok(line)) = lines.next() {
                    let envelope = RequestEnvelope::parse(line.as_bytes()).expect("a request");
                    let outcome = match envelope.request {
                        ControlRequest::Hello { .. } => Ok(ControlResponse::Hello {
                            protocol: 1,
                            pandra_version: "0.0.0".to_owned(),
                            methods: Vec::new(),
                        }),
                        request => {
                            let _ = sender.send(request);
                            Ok(answer.clone())
                        }
                    };
                    let response = ResponseEnvelope {
                        id: Some(envelope.id),
                        outcome,
                    };
                    let _ = writer.write_all(&response.to_line());
                }
            }
        });
        Self { path, requests }
    }

    /// The request the hook sent, which must be exactly one.
    fn request(&self) -> ControlRequest {
        let request = self.requests.try_recv().expect("the hook sent a request");
        assert!(
            self.requests.try_recv().is_err(),
            "the hook sent one request"
        );
        request
    }
}

/// Starts `pandra __tui-hook <harness> <event>` with piped streams, reporting to the owner at
/// `socket`, with `extra` in its environment.
fn spawn_hook(
    sandbox: &Sandbox,
    socket: &Path,
    harness: &str,
    event: &str,
    extra: &[(&str, &str)],
) -> Child {
    let socket = socket.to_str().expect("a UTF-8 path");
    let env = [
        [("PANDRA_TUI_SOCKET", socket), ("PANDRA_RUN_ID", RUN)].as_slice(),
        extra,
    ]
    .concat();
    sandbox
        .command(sandbox.root.path(), ["__tui-hook", harness, event], &env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the hook")
}

/// Runs `pandra __tui-hook <harness> <event>` with `input` on its standard input, reporting to the
/// owner at `socket`, with `extra` in its environment.
fn hook(
    sandbox: &Sandbox,
    socket: &Path,
    harness: &str,
    event: &str,
    input: &[u8],
    extra: &[(&str, &str)],
) -> Output {
    let mut child = spawn_hook(sandbox, socket, harness, event, extra);
    let mut stdin = child.stdin.take().expect("its input");
    let input = input.to_vec();
    // The hook may stop reading early, which ends this write with a broken pipe.
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let output = child.wait_with_output().expect("wait for the hook");
    writer.join().expect("the input was written");
    assert_eq!(
        text(&output.stdout),
        "",
        "the hook prints nothing on stdout"
    );
    output
}

fn allowed() -> ControlResponse {
    ControlResponse::TuiTurn(TuiTurn::Allowed)
}

fn started() -> ControlResponse {
    ControlResponse::TuiSessionStarted {
        session_id: SESSION.parse::<SessionId>().expect("a session ID"),
    }
}

fn turn_check(native_id: &str) -> ControlRequest {
    ControlRequest::TuiTurnCheck {
        run_id: RUN.parse().expect("a run ID"),
        native_id: native_id.to_owned(),
    }
}

/// A socket path nothing listens on.
fn nobody(sandbox: &Sandbox) -> PathBuf {
    sandbox.root.path().join("nobody.sock")
}

fn bytes(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("JSON")
}

#[test]
fn a_block_is_exit_2_with_the_reason() {
    let sandbox = Sandbox::new();
    let blocked = TuiTurn::Blocked {
        reason: "session 1 is in use by another Pandra process".to_owned(),
    };
    let owner = ScriptedOwner::start(sandbox.root.path(), ControlResponse::TuiTurn(blocked));
    let input = bytes(&json!({ "session_id": "abc", "prompt": "secret words" }));
    let out = hook(&sandbox, &owner.path, "claude-code", "prompt", &input, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stderr),
        "session 1 is in use by another Pandra process\n"
    );
    assert_eq!(owner.request(), turn_check("abc"));
}

#[test]
fn each_harness_payload_names_its_conversation() {
    let rows = [
        (
            "claude-code",
            json!({ "session_id": "c1", "transcript_path": "/h/c1.jsonl", "prompt": "x" }),
            "c1",
        ),
        (
            "pi",
            json!({ "event": "input", "sessionFile": "/h/sessions/2026_p1.jsonl" }),
            "2026_p1",
        ),
        (
            "antigravity",
            json!({
                "conversationId": "a1", "rootConversationId": "a1",
                "hookEventName": "PreInvocation", "transcriptPath": "/h/a1/transcript_full.jsonl",
                "lastUserInput": "x",
            }),
            "a1",
        ),
    ];
    for (harness, input, native_id) in rows {
        let sandbox = Sandbox::new();
        let owner = ScriptedOwner::start(sandbox.root.path(), allowed());
        let out = hook(
            &sandbox,
            &owner.path,
            harness,
            "prompt",
            &bytes(&input),
            &[],
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "{harness}: {}",
            text(&out.stderr)
        );
        assert_eq!(owner.request(), turn_check(native_id), "{harness}");
        assert_eq!(
            text(&out.stderr),
            "",
            "{harness}: an allowed turn says nothing"
        );
    }
}

#[test]
fn a_subagent_payload_is_let_through() {
    let rows = [
        (
            "claude-code",
            json!({ "session_id": "abc", "agent_id": "a1", "prompt": "x" }),
        ),
        (
            "antigravity",
            json!({
                "conversationId": "sub", "rootConversationId": "abc",
                "hookEventName": "PreInvocation",
            }),
        ),
    ];
    for (harness, input) in rows {
        let sandbox = Sandbox::new();
        let out = hook(
            &sandbox,
            &nobody(&sandbox),
            harness,
            "prompt",
            &bytes(&input),
            &[],
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "{harness}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
fn a_conversation_without_a_transcript_is_let_through() {
    // Codex's `/side` thread keeps no transcript, so no other process can resume or hold it: the
    // owner records nothing for it and its turns go on, here with no owner at all.
    let sandbox = Sandbox::new();
    let rows = [
        (
            "its start",
            "session-start",
            json!({ "session_id": "side", "source": "fork", "transcript_path": null }),
        ),
        (
            "its turn",
            "prompt",
            json!({ "session_id": "side", "transcript_path": null, "prompt": "x" }),
        ),
    ];
    for (name, event, input) in rows {
        let out = hook(
            &sandbox,
            &nobody(&sandbox),
            "codex",
            event,
            &bytes(&input),
            &[],
        );
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
    }
}

#[test]
fn input_over_one_mib_blocks() {
    let sandbox = Sandbox::new();
    let owner = ScriptedOwner::start(sandbox.root.path(), allowed());
    // A valid payload that the padding after it takes one byte past the bound. The input stays
    // open, as a stream that never ends would: the hook must stop at the bound, not at the end.
    let mut input = bytes(&json!({ "session_id": "abc" }));
    input.resize(MAX_INPUT + 1, b' ');
    let mut child = spawn_hook(&sandbox, &owner.path, "claude-code", "prompt", &[]);
    let mut stdin = child.stdin.take().expect("its input");
    stdin
        .write_all(&input)
        .expect("the bound and one byte are read");
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().expect("look at the hook").is_none() {
        if Instant::now() > deadline {
            child.kill().expect("kill the hook");
            panic!("the hook waits for the end of an input past the bound");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().expect("wait for the hook");
    drop(stdin);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), "the hook input is too large\n");
    assert!(owner.requests.try_recv().is_err(), "nothing was asked");

    input.truncate(MAX_INPUT);
    let out = hook(&sandbox, &owner.path, "claude-code", "prompt", &input, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn an_unreachable_owner_blocks() {
    let sandbox = Sandbox::new();
    let input = bytes(&json!({ "session_id": "abc", "prompt": "x" }));
    let out = hook(
        &sandbox,
        &nobody(&sandbox),
        "claude-code",
        "prompt",
        &input,
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).starts_with("Pandra could not check this conversation"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn sources_map_by_name() {
    let claude = |source: &str| json!({ "session_id": "t1", "source": source, "transcript_path": "/h/t1.jsonl" });
    let pi = |reason: &str| json!({ "event": "session_start", "sessionFile": "/h/s1.jsonl", "reason": reason });
    // Antigravity CLI names no source: a new conversation's start is a startup, which the owner
    // takes as a new conversation once the launch's is known.
    let agy = json!({
        "conversationId": "g1", "rootConversationId": "g1", "hookEventName": "SessionStart",
        "transcriptPath": "/h/g1/transcript_full.jsonl",
    });
    // One row per source name, and one per input shape.
    let reported = [
        (
            "claude-code",
            claude("startup"),
            "t1",
            "/h/t1.jsonl",
            TuiSource::Startup,
        ),
        (
            "claude-code",
            claude("resume"),
            "t1",
            "/h/t1.jsonl",
            TuiSource::Resume,
        ),
        (
            "claude-code",
            claude("clear"),
            "t1",
            "/h/t1.jsonl",
            TuiSource::Clear,
        ),
        (
            "codex",
            claude("fork"),
            "t1",
            "/h/t1.jsonl",
            TuiSource::Fork,
        ),
        ("pi", pi("new"), "s1", "/h/s1.jsonl", TuiSource::New),
        (
            "antigravity",
            agy,
            "g1",
            "/h/g1/transcript_full.jsonl",
            TuiSource::Startup,
        ),
    ];
    for (harness, input, native_id, transcript, source) in reported {
        let sandbox = Sandbox::new();
        let owner = ScriptedOwner::start(sandbox.root.path(), started());
        let out = hook(
            &sandbox,
            &owner.path,
            harness,
            "session-start",
            &bytes(&input),
            &[],
        );
        assert_eq!(out.status.code(), Some(0), "{harness} {input}");
        assert_eq!(
            owner.request(),
            ControlRequest::TuiSessionStart {
                run_id: RUN.parse().expect("a run ID"),
                native_id: native_id.to_owned(),
                source,
                transcript_path: Some(transcript.to_owned()),
            },
            "{harness} {input}"
        );
    }
}

#[test]
fn other_sources_are_let_through_without_asking() {
    // A compaction, Pi's reload, and a source this Pandra does not know.
    let unasked = [
        (
            "claude-code",
            json!({ "session_id": "t1", "source": "compact" }),
        ),
        (
            "pi",
            json!({ "event": "session_start", "sessionFile": "/h/s1.jsonl", "reason": "reload" }),
        ),
        ("codex", json!({ "session_id": "t1", "source": "teleport" })),
    ];
    for (harness, input) in unasked {
        let sandbox = Sandbox::new();
        let out = hook(
            &sandbox,
            &nobody(&sandbox),
            harness,
            "session-start",
            &bytes(&input),
            &[],
        );
        assert_eq!(out.status.code(), Some(0), "{harness} {input}");
    }
}

#[test]
fn a_pi_switch_checks_its_target() {
    let sandbox = Sandbox::new();
    let blocked = TuiTurn::Blocked {
        reason: "in use".to_owned(),
    };
    let owner = ScriptedOwner::start(sandbox.root.path(), ControlResponse::TuiTurn(blocked));
    let input =
        json!({ "event": "session_before_switch", "sessionFile": "/h/sessions/other.jsonl" });
    let out = hook(&sandbox, &owner.path, "pi", "switch", &bytes(&input), &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(text(&out.stderr), "in use\n");
    assert_eq!(owner.request(), turn_check("other"));

    let input = json!({ "event": "session_before_switch" });
    let out = hook(
        &sandbox,
        &nobody(&sandbox),
        "pi",
        "switch",
        &bytes(&input),
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn the_hook_runs_in_the_guest() {
    let sandbox = Sandbox::new();
    let owner = ScriptedOwner::start(sandbox.root.path(), allowed());
    let input = bytes(&json!({ "session_id": "abc", "prompt": "x" }));
    let out = hook(
        &sandbox,
        &owner.path,
        "claude-code",
        "prompt",
        &input,
        &[("PANDRA_GUEST", "1")],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(owner.request(), turn_check("abc"));
}
