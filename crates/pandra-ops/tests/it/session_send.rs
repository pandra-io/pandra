//! Messages sent to a headless run through `run_in`, as `session send` sends them: the run that
//! takes a message into a turn of its own ends with that turn, and one whose turn fails with a
//! message unread says so.

use pandra_fs::CancelToken;
use pandra_ops::session::{WaitRequest, session_wait};
use pandra_protocol::{IssueCode, Outcome};
use pandra_test_support::claude_steps::{expect_message, lifecycle};
use pandra_test_support::{MESSAGE_ACK, PROMPT_ACK, Scenario, Step};
use serde_json::json;

use crate::common::runs::{RunFixture, acknowledged, request, send_message};

mod background;

#[tokio::test]
async fn a_message_s_own_turn_is_the_run_s_last() {
    let f = RunFixture::with_scenario(&Scenario::message_next_turn()).await;
    let cx = f.context(&[]);
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&cx, "Use v2.").await
    };
    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.text).as_deref(),
        Some("Second."),
        "the last turn's answer"
    );
    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(20), Some(10)),
        "both turns' usage"
    );
    let session = outcome.result.session_id.expect("a session").to_string();
    let kept = session_wait(
        &cx,
        WaitRequest {
            session,
            timeout: None,
        },
    )
    .await
    .expect("the run ended");
    assert_eq!(
        (kept.usage, kept.answer.and_then(|answer| answer.text)),
        (Some(usage), Some("Second.".to_owned())),
        "what the run kept for session wait"
    );
}

#[tokio::test]
async fn a_failed_turn_warns_of_the_message_it_left_unread() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": "the model failed",
            "user_message_uuid": "${prompt}",
            "user_message_uuids": ["${prompt}"],
        })),
    ]);
    let f = RunFixture::with_scenario(&scenario).await;
    let cx = f.context(&[]);
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&cx, "Use v2.").await
    };
    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);
    assert!(sent.is_ok(), "accepted: {sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(
        unread_warnings(&f),
        [(
            "1 message(s) the harness took were not read, because the turn ended as failed; resume the session with them".to_owned(),
            Some(json!({"count": 1}))
        )]
    );
}

/// The message and details of each `messages_not_read` warning of `f`'s run.
fn unread_warnings(f: &RunFixture) -> Vec<(String, Option<serde_json::Value>)> {
    f.warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::MessagesNotRead)
        .map(|issue| (issue.message, issue.details))
        .collect()
}

#[tokio::test]
async fn a_harness_that_fails_without_ending_the_turn_warns_of_a_failed_turn() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::CloseStdout,
    ]);
    let f = RunFixture::with_scenario(&scenario).await;
    let cx = f.context(&[]);
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&cx, "Use v2.").await
    };
    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);
    assert!(sent.is_ok(), "accepted: {sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(
        unread_warnings(&f),
        [(
            "1 message(s) the harness took were not read, because the turn ended as failed; resume the session with them".to_owned(),
            Some(json!({"count": 1}))
        )]
    );
}

#[tokio::test]
async fn a_run_stopped_before_the_turn_ends_warns_of_an_interrupted_turn() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::WaitSignal,
        Step::Exit(1),
    ]);
    let f = RunFixture::with_scenario(&scenario).await;
    let (stop, hard) = (CancelToken::new(), CancelToken::new());
    // A second interrupt skips the wait for the harness to end the interrupted turn.
    let cx = f
        .context(&[])
        .with_cancel(stop.clone())
        .with_hard_cancel(hard.clone());
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        let sent = send_message(&cx, "Use v2.").await;
        hard.cancel();
        stop.cancel();
        sent
    };
    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);
    assert!(sent.is_ok(), "accepted: {sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    assert_eq!(
        unread_warnings(&f),
        [(
            "1 message(s) the harness took were not read, because the turn ended as interrupted; resume the session with them".to_owned(),
            Some(json!({"count": 1}))
        )]
    );
}

mod command {
    //! `session send` as a command: selecting the session, reaching its owner, the errors each
    //! answer becomes, and the checks before anything is connected to.

    use std::fs;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    use pandra_ops::session::{ResumePrompt, SendRequest, session_send_in};
    use pandra_ops::testing::{ContextBuilder, begin_root};
    use pandra_ops::{
        ContextOptions, OpError, PlannedWorkspace, Run, RunOwner, allocate_session_id,
    };
    use pandra_protocol::{
        ControlErrorCode, ControlFailure, ControlRequest, ControlResponse, ErrorCode, MESSAGE_MAX,
        Origin, RequestEnvelope, ResponseEnvelope, RunId, SessionId, SessionState,
    };
    use pandra_test_support::{Scenario, hermetic_env, workspace_bin};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::UnixListener;

    use crate::common::command_with_env;
    use crate::common::runs::{RunFixture, request};
    use crate::remove::Fixture;

    async fn send(f: &Fixture, session: &str, text: ResumePrompt) -> Result<(), OpError> {
        let request = SendRequest {
            session: session.to_owned(),
            text,
        };
        session_send_in(&f.cx, request, f.temp.path())
            .await
            .map(|_| ())
    }

    fn text(text: &str) -> ResumePrompt {
        ResumePrompt::Text(text.to_owned())
    }

    /// A session that a live run of a second owner holds, whose socket that owner removed as it
    /// stopped serving, so a test can listen there itself.
    async fn orphaned(f: &Fixture) -> (SessionId, Run, PathBuf) {
        let owner = RunOwner::start_in(&f.cx, f.temp.path()).expect("start owning runs");
        let socket = owner.socket_path().to_owned();
        let mut run = begin_root(
            &f.cx,
            &owner,
            pandra_protocol::InteractionMode::Headless,
            None,
        )
        .expect("begin");
        let new = f
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await;
        let session = f.create(&mut run, new).await;
        drop(owner);
        (session, run, socket)
    }

    /// A context of `f`'s home with `PANDRA_RUN_ID` set to `value` when there is one.
    fn with_run_id(f: &Fixture, value: Option<&str>) -> pandra_ops::Context {
        ContextBuilder::new(f.temp.path().join("reviewer"))
            .vars(hermetic_env(f.temp.path()))
            .vars(value.map(|value| ("PANDRA_RUN_ID", value)))
            .build()
            .expect("HOME is set")
    }

    /// What the owner a test plays answers `send` with.
    enum Answer {
        Failure(ControlErrorCode, &'static str),
        Close,
    }

    /// Listens at `socket` as an owner: says hello, reads one `send` request, answers it as
    /// `answer` says, and returns the request.
    fn play_owner(socket: &Path, answer: Answer) -> tokio::task::JoinHandle<ControlRequest> {
        let listener = UnixListener::bind(socket).expect("bind");
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            let hello = lines.next_line().await.expect("read").expect("a hello");
            let hello = RequestEnvelope::parse(hello.as_bytes()).expect("a request");
            let greeted = ResponseEnvelope {
                id: Some(hello.id),
                outcome: Ok(ControlResponse::Hello {
                    protocol: 1,
                    pandra_version: "0.0.0".to_owned(),
                    methods: vec!["send".to_owned()],
                }),
            };
            write.write_all(&greeted.to_line()).await.expect("write");
            let line = lines.next_line().await.expect("read").expect("a request");
            let request = RequestEnvelope::parse(line.as_bytes()).expect("a request");
            if let Answer::Failure(code, message) = answer {
                let failed = ResponseEnvelope {
                    id: Some(request.id),
                    outcome: Err(ControlFailure {
                        code,
                        message: message.to_owned(),
                        server_range: None,
                        client_range: None,
                        error: None,
                    }),
                };
                write.write_all(&failed.to_line()).await.expect("write");
            }
            request.request
        })
    }

    #[tokio::test]
    async fn each_refusal_of_the_owner_has_its_code() {
        let rows = [
            (
                "not headless",
                Answer::Failure(ControlErrorCode::NotHeadless, "x"),
                ErrorCode::SessionNotHeadless,
            ),
            (
                "refused",
                Answer::Failure(ControlErrorCode::HarnessRefused, "busy \u{1b}[31m"),
                ErrorCode::HarnessFailed,
            ),
            (
                "a command",
                Answer::Failure(ControlErrorCode::PromptIsCommand, "/mcp"),
                ErrorCode::PromptIsCommand,
            ),
            (
                "not taken",
                Answer::Failure(ControlErrorCode::NotTaken, "x"),
                ErrorCode::SendTimeout,
            ),
            (
                "unconfirmed",
                Answer::Failure(ControlErrorCode::Unconfirmed, "x"),
                ErrorCode::SendUnconfirmed,
            ),
            (
                "ended",
                Answer::Failure(ControlErrorCode::RunNotFound, "x"),
                ErrorCode::SessionNotRunning,
            ),
            ("connection lost", Answer::Close, ErrorCode::SendUnconfirmed),
        ];
        for (name, answer, code) in rows {
            let f = Fixture::new().await;
            let (session, _run, socket) = orphaned(&f).await;
            let owner = play_owner(&socket, answer);
            let error = send(&f, &session.to_string(), text("Use v2."))
                .await
                .expect_err(name);
            assert_eq!(error.code(), code, "{name}: {error}");
            assert!(
                !error.to_string().contains('\u{1b}'),
                "{name}: the harness's text is escaped: {error}"
            );
            if code == ErrorCode::HarnessFailed {
                assert_eq!(error.to_error_object().origin, Origin::Harness, "{name}");
            }
            owner.await.expect("the owner ran");
        }
    }

    /// How the run of an [`ending_owner`] ends as the connection comes in.
    enum Ending {
        /// It dies, leaving its session as it was, and the connection closes before `hello`.
        Dies,
        /// It finishes as the end says, leaving its session idle, and the connection closes
        /// before `hello`.
        Finishes(pandra_ops::RunEnd),
        /// It dies and its session is removed, and the connection closes before `hello`.
        Removed(SessionId, PathBuf),
        /// It finishes, the run `next` resumes its session, and the connection closes before
        /// `hello`; `next` keeps the session until the sender is dropped or sends.
        TakenOver {
            session: SessionId,
            next: Box<Run>,
            done: tokio::sync::oneshot::Receiver<()>,
        },
        /// It dies, and the owner answers `hello` and closes the connection at once, so the
        /// request cannot be written.
        ClosesAfterHello,
    }

    /// Listens at `socket` as an owner whose run ends as the connection comes in, as `ending`
    /// says; the run's session lock is released either way.
    fn ending_owner(
        socket: &Path,
        run: Run,
        cx: pandra_ops::Context,
        ending: Ending,
    ) -> tokio::task::JoinHandle<()> {
        let listener = UnixListener::bind(socket).expect("bind");
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            match ending {
                Ending::Dies => drop(run),
                Ending::Finishes(end) => run.finish(&cx, end).expect("finished"),
                Ending::Removed(session, root) => {
                    drop(run);
                    pandra_ops::session::remove_session_in(
                        &cx,
                        &session,
                        pandra_ops::Force::No,
                        &root,
                    )
                    .await
                    .expect("removed");
                }
                Ending::TakenOver {
                    session,
                    mut next,
                    done,
                } => {
                    run.finish(&cx, crate::remove::INTERRUPTED)
                        .expect("finished");
                    let sessions = pandra_state::Sessions::open(cx.dirs()).expect("sessions");
                    let pandra_state::LockAttempt::Acquired(lock) =
                        sessions.try_lock_session(&session).expect("tried")
                    else {
                        panic!("session {session} is free");
                    };
                    next.activate_session(&cx, &session, lock)
                        .expect("activated");
                    drop(stream);
                    let _ = done.await;
                    drop(next);
                    return;
                }
                Ending::ClosesAfterHello => {
                    drop(run);
                    let mut lines = BufReader::new(stream);
                    let mut hello = String::new();
                    lines.read_line(&mut hello).await.expect("a hello");
                    let hello = RequestEnvelope::parse(hello.as_bytes()).expect("a request");
                    let stream = lines.into_inner().into_std().expect("a socket");
                    let greeted = ResponseEnvelope {
                        id: Some(hello.id),
                        outcome: Ok(ControlResponse::Hello {
                            protocol: 1,
                            pandra_version: "0.0.0".to_owned(),
                            methods: vec!["send".to_owned()],
                        }),
                    };
                    // Closed with no await after the write, so the client, on this test's
                    // current-thread runtime, cannot write its request before the close.
                    std::io::Write::write_all(&mut &stream, &greeted.to_line()).expect("write");
                    drop(stream);
                    return;
                }
            }
            drop(stream);
        })
    }

    #[tokio::test]
    async fn an_owner_that_ends_before_the_connection_is_not_running() {
        let f = Fixture::new().await;
        let (session, run, socket) = orphaned(&f).await;
        let owner = ending_owner(&socket, run, f.cx.clone(), Ending::Dies);
        let error = send(&f, &session.to_string(), text("Use v2."))
            .await
            .expect_err("ended");
        assert_eq!(error.code(), ErrorCode::SessionNotRunning, "{error}");
        owner.await.expect("the owner ran");

        // A run that finished leaves its session idle, which the step resumes.
        let f = Fixture::new().await;
        let (session, mut run, socket) = orphaned(&f).await;
        run.update_session(&f.cx, &session, |record| record.resumable = true)
            .expect("updated");
        let owner = ending_owner(
            &socket,
            run,
            f.cx.clone(),
            Ending::Finishes(crate::remove::INTERRUPTED),
        );
        let error = send(&f, &session.to_string(), text("Use v2."))
            .await
            .expect_err("ended");
        assert_eq!(
            (error.code(), error.to_error_object().remediation.len()),
            (ErrorCode::SessionNotRunning, 1),
            "the session as it is now, idle: {error}"
        );
        owner.await.expect("the owner ran");
    }

    #[tokio::test]
    async fn an_owner_that_ends_as_the_request_goes_out_is_not_running() {
        let f = Fixture::new().await;
        let (session, run, socket) = orphaned(&f).await;
        let owner = ending_owner(&socket, run, f.cx.clone(), Ending::ClosesAfterHello);
        let sent = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            send(&f, &session.to_string(), text("Use v2.")),
        )
        .await
        .expect("the send ends");
        owner.await.expect("the owner ran");
        let error = sent.expect_err("ended");
        assert_eq!(error.code(), ErrorCode::SessionNotRunning, "{error}");
    }

    #[tokio::test]
    async fn an_owner_still_running_that_cannot_be_reached_is_an_io_error() {
        let f = Fixture::new().await;
        // Nothing listens at the socket of the run, which still holds its session.
        let (session, _run, _socket) = orphaned(&f).await;
        let error = send(&f, &session.to_string(), text("Use v2."))
            .await
            .expect_err("unreachable");
        assert_eq!(error.code(), ErrorCode::IoError, "{error}");
    }

    #[tokio::test]
    async fn a_session_another_run_took_as_its_owner_ended_is_not_running() {
        let f = Fixture::new().await;
        let (session, mut run, socket) = orphaned(&f).await;
        run.update_session(&f.cx, &session, |record| record.resumable = true)
            .expect("updated");
        let (done, waiting) = tokio::sync::oneshot::channel();
        let ending = Ending::TakenOver {
            session,
            next: Box::new(f.begin()),
            done: waiting,
        };
        let owner = ending_owner(&socket, run, f.cx.clone(), ending);
        let sent = send(&f, &session.to_string(), text("Use v2.")).await;
        let _ = done.send(());
        owner.await.expect("the owner ran");
        let error = sent.expect_err("ended");
        assert_eq!(error.code(), ErrorCode::SessionNotRunning, "{error}");
    }

    #[tokio::test]
    async fn a_session_removed_as_its_owner_ends_is_not_found() {
        let f = Fixture::new().await;
        let (session, run, socket) = orphaned(&f).await;
        let ending = Ending::Removed(session, f.temp.path().to_owned());
        let owner = ending_owner(&socket, run, f.cx.clone(), ending);
        let error = send(&f, &session.to_string(), text("Use v2."))
            .await
            .expect_err("removed");
        assert_eq!(error.code(), ErrorCode::SessionNotFound, "{error}");
        owner.await.expect("the owner ran");
    }

    #[tokio::test]
    async fn the_step_of_an_unconfirmed_message_shows_the_session_s_log() {
        let f = Fixture::new().await;
        let (session, _run, socket) = orphaned(&f).await;
        let owner = play_owner(&socket, Answer::Failure(ControlErrorCode::Unconfirmed, "x"));
        let error = send(&f, &session.to_string(), text("Use v2."))
            .await
            .expect_err("unconfirmed");
        owner.await.expect("the owner ran");
        let step = error.to_error_object().remediation[0]
            .command
            .clone()
            .expect("a command");
        let mut words = shlex::split(&step).expect("a shell command line");
        assert_eq!(
            words[1..],
            ["logs".to_owned(), session.to_string()],
            "{step}"
        );
        words[0] = workspace_bin("pandra").to_str().expect("UTF-8").to_owned();
        let out = command_with_env(&words[0], f.cx.env_vars())
            .args(&words[1..])
            .current_dir(f.cx.current_dir())
            .output()
            .expect("the step ran");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn the_sending_run_comes_from_pandra_run_id() {
        let other: RunId = "0123456789abcdef0123456789abcdef".parse().expect("an ID");
        let rows = [
            ("unset", None, None),
            ("empty", Some(""), None),
            (
                "a run",
                Some("0123456789abcdef0123456789abcdef"),
                Some(other),
            ),
        ];
        for (name, value, from_run) in rows {
            let f = Fixture::new().await;
            let (session, _run, socket) = orphaned(&f).await;
            let owner = play_owner(&socket, Answer::Failure(ControlErrorCode::RunNotFound, "x"));
            let cx = with_run_id(&f, value);
            let request = SendRequest {
                session: session.to_string(),
                text: text("Use v2."),
            };
            let _ = session_send_in(&cx, request, f.temp.path()).await;
            let sent = owner.await.expect("the owner ran");
            assert!(
                matches!(sent, ControlRequest::Send { from_run: sent, .. } if sent == from_run),
                "{name}: {sent:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_input_is_checked_before_anything_is_reached() {
        let f = Fixture::new().await;
        let rows = [
            ("empty", text(""), ErrorCode::UsageError),
            (
                "too long",
                text(&"a".repeat(MESSAGE_MAX + 1)),
                ErrorCode::UsageError,
            ),
            (
                "not UTF-8",
                ResumePrompt::Stdin(vec![0xff, 0xfe]),
                ErrorCode::UsageError,
            ),
        ];
        for (name, message, code) in rows {
            // The session does not exist: reaching for it would fail otherwise.
            let error = send(&f, "nosuch", message).await.expect_err(name);
            assert_eq!(error.code(), code, "{name}: {error}");
        }
        // Standard input read to one byte past the bound, ending inside a valid character.
        let mut cut = vec![b'a'; MESSAGE_MAX];
        cut.push("\u{e9}".as_bytes()[0]);
        let error = send(&f, "nosuch", ResumePrompt::Stdin(cut))
            .await
            .expect_err("too long");
        assert_eq!(
            (error.code(), error.to_string()),
            (
                ErrorCode::UsageError,
                format!("a message has at most {MESSAGE_MAX} bytes; standard input has more")
            ),
            "too long, not malformed"
        );
        let cx = with_run_id(&f, Some("not-a-run"));
        let request = SendRequest {
            session: "nosuch".to_owned(),
            text: text("Use v2."),
        };
        let error = session_send_in(&cx, request, f.temp.path())
            .await
            .expect_err("a malformed PANDRA_RUN_ID");
        let object = error.to_error_object();
        assert_eq!(
            (object.code, object.issues[0].details.clone()),
            (
                ErrorCode::PreflightFailed,
                Some(serde_json::json!({"reason": "malformed"}))
            )
        );
        let longest = "a".repeat(MESSAGE_MAX);
        let rows = [
            ("as text", text(&longest)),
            (
                "on standard input",
                ResumePrompt::Stdin(longest.into_bytes()),
            ),
        ];
        for (name, message) in rows {
            let error = send(&f, "nosuch", message).await.expect_err("no session");
            assert_eq!(
                error.code(),
                ErrorCode::SessionNotFound,
                "the longest message is taken {name}"
            );
        }
    }

    #[tokio::test]
    async fn a_session_no_run_owns_takes_no_message() {
        let f = Fixture::new().await;
        let (idle, _) = f.idle_session().await;
        let error = send(&f, &idle.to_string(), text("Use v2."))
            .await
            .expect_err("idle");
        assert_eq!(error.code(), ErrorCode::SessionNotRunning, "{error}");
        assert_eq!(
            error.to_error_object().remediation.len(),
            1,
            "a resume step"
        );

        // An owner that died left its record naming it and released the lock.
        let mut run = f.begin();
        let new = f
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await;
        let died = f.create(&mut run, new).await;
        drop(run);
        let error = send(&f, &died.to_string(), text("Use v2."))
            .await
            .expect_err("died");
        assert_eq!(error.code(), ErrorCode::SessionNotRunning, "{error}");

        let error = send(&f, "nosuch", text("Use v2."))
            .await
            .expect_err("unknown");
        assert_eq!(error.code(), ErrorCode::SessionNotFound, "{error}");
    }

    #[tokio::test]
    async fn an_unavailable_session_has_no_resume_step() {
        let f = Fixture::new().await;
        let (id, _) = f.idle_session().await;
        let sessions = f.sessions();
        let mut record = sessions.read(&id).expect("readable").expect("a record");
        record.state = SessionState::Unavailable;
        let pandra_state::LockAttempt::Acquired(lock) =
            sessions.try_lock_session(&id).expect("tried")
        else {
            panic!("the idle session's lock is free");
        };
        sessions.update(&lock, &record).expect("written");
        drop(lock);
        let error = send(&f, &id.to_string(), text("Use v2."))
            .await
            .expect_err("unavailable");
        assert_eq!(error.code(), ErrorCode::SessionNotRunning, "{error}");
        assert!(error.to_error_object().remediation.is_empty(), "{error}");
    }

    #[tokio::test]
    async fn a_socket_outside_the_owners_directories_is_not_connected_to() {
        let f = Fixture::new().await;
        let (session, run, _) = orphaned(&f).await;
        let sessions = f.sessions();
        let mut record = sessions
            .read_run(run.id())
            .expect("readable")
            .expect("a record");
        let elsewhere = f.temp.path().join("elsewhere.sock");
        record.socket = Some(elsewhere.to_str().expect("UTF-8").to_owned());
        sessions.write_run(&record).expect("written");
        let _listener = UnixListener::bind(&elsewhere).expect("bind");
        let error = send(&f, &session.to_string(), text("Use v2."))
            .await
            .expect_err("refused");
        assert_eq!(error.code(), ErrorCode::PathInvalid, "{error}");
    }

    #[tokio::test]
    async fn the_resume_step_resumes_the_session_with_the_message() {
        let f = RunFixture::with_scenario(&Scenario::answer("Done.")).await;
        let config = f.temp.path().join("chosen.toml");
        fs::write(&config, "").expect("write the configuration");
        let cx = f.context_with(
            ContextOptions {
                config_file: Some(config.clone()),
                ..ContextOptions::default()
            },
            &[],
        );
        let outcome = f.run_in(&cx, request()).await;
        let session = outcome.result.session_id.expect("a session");
        let request = SendRequest {
            session: session.to_string(),
            text: text("Use v2."),
        };
        let error = session_send_in(&cx, request, f.temp.path())
            .await
            .expect_err("not running");
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::SessionNotRunning);
        let step = object.remediation[0].command.clone().expect("a command");
        assert!(step.contains("--config-file"), "{step}");
        let mut words = shlex::split(&step).expect("a shell command line");
        words[0] = workspace_bin("pandra").to_str().expect("UTF-8").to_owned();
        let mut child = command_with_env(&words[0], cx.env_vars())
            .args(&words[1..])
            .current_dir(cx.current_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the step");
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(b"Use v2.")
            .expect("write the message");
        let out = child.wait_with_output().expect("the step ran");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let prompts: Vec<String> = f
            .harness()
            .invocations()
            .into_iter()
            .flat_map(|invocation| invocation.stdin)
            .filter(|line| line.contains("\"content\":\"Use v2.\""))
            .collect();
        assert_eq!(prompts.len(), 1, "the resume took the message");
    }
}

#[tokio::test]
async fn a_completed_turn_s_usage_survives_a_harness_that_exits_during_the_hand_over() {
    // The prompt's turn completes, with the message queued for a turn of its own, and the
    // harness exits before that turn.
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(pandra_test_support::claude_steps::named_result(
            "First.",
            &["${prompt}"],
        )),
        Step::Exit(0),
    ]);
    let f = RunFixture::with_scenario(&scenario).await;
    let cx = f.context(&[]);
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&cx, "Use v2.").await
    };
    let (outcome, _) = tokio::join!(f.run_in(&cx, request()), sent);
    assert_ne!(
        outcome.result.outcome,
        Outcome::Completed,
        "the harness exited"
    );
    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(10), Some(5)),
        "the completed turn's usage"
    );
}
