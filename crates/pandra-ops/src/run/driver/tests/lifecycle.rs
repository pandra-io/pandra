//! A run from start to end: the checks before the prompt, a turn, cancellation, the exits, and
//! the MCP servers a run waits for.

use super::*;

/// The step that reads the `initialize` request, then `tail`.
fn after_initialize(tail: impl IntoIterator<Item = Step>) -> Scenario {
    let mut scenario = Scenario::answer("unused");
    scenario.steps.truncate(1);
    scenario.steps.extend(tail);
    scenario
}

fn exit(status: ExitStatus) -> ExitInfo {
    ExitInfo {
        status,
        signalled_by_pandra: true,
    }
}

#[tokio::test]
async fn a_turn_reports_its_activity() {
    let (mut f, _harness) = Fixture::new(&Scenario::answer("LGTM")).await;
    let mut controller = f.ready(limits()).await;

    let turn = bounded(f.submit(&mut controller))
        .await
        .expect("the turn ends");
    assert_eq!(turn.outcome, Outcome::Completed);
    assert_eq!(turn.answer.as_deref(), Some("LGTM"));
    assert_eq!(
        f.run_events(),
        [Event::Activity(ConversationUpdate::AgentMessage {
            text: "LGTM".to_owned()
        })]
    );
    let record = f.record();
    // The turn's result says the harness stored the conversation.
    assert!(record.resumable);

    let end = bounded(controller.close(&f.cx)).await.expect("closed");
    assert_eq!(end.exit.status, ExitStatus::Code(0));
}

#[test]
fn listed_commands_and_leading_slashes_are_refused() {
    let rows = [
        (
            "listed command refused",
            ["mcp"].as_slice(),
            LiteralPrompts::RefuseListedCommands,
            "/mcp x",
            Some("mcp"),
        ),
        (
            "literal prompts allow listed command",
            ["mcp"].as_slice(),
            LiteralPrompts::Always,
            "/mcp x",
            None,
        ),
        (
            "leading slash refused",
            [].as_slice(),
            LiteralPrompts::RefuseLeadingSlash,
            "/lint the change",
            Some("lint"),
        ),
        (
            "non-leading slash allowed",
            [].as_slice(),
            LiteralPrompts::RefuseLeadingSlash,
            "lint /tmp/a",
            None,
        ),
    ];
    for (name, commands, literal_prompts, prompt, expected_command) in rows {
        let listed: Vec<String> = commands.iter().map(|c| (*c).to_owned()).collect();
        let result = refuse_listed_command(&listed, literal_prompts, prompt);
        match expected_command {
            Some(command) => {
                let refused = result.expect_err(name).to_error_object();
                assert_eq!(
                    (refused.code, refused.details),
                    (
                        ErrorCode::PromptIsCommand,
                        Some(json!({ "command": command }))
                    ),
                    "{name}"
                );
            }
            None => assert!(result.is_ok(), "{name}: {result:?}"),
        }
    }
}

#[tokio::test]
async fn mode_mismatch_fails_before_the_prompt() {
    let (mut f, harness) = Fixture::new(&Scenario::mode("default")).await;
    let (controller, report) = bounded(f.open(limits())).await.expect("ready");

    let error = check_ready(&report, &steps(&pinned(), &login_steps())).expect_err("another mode");
    assert_eq!(error.code(), ErrorCode::PermissionModeUnavailable);
    let object = error.to_error_object();
    assert!(object.message.contains("auto mode"), "{}", object.message);
    let [step] = object.remediation.as_slice() else {
        panic!("one step: {:?}", object.remediation);
    };
    assert!(step.needs_user);
    assert_eq!(
        step.command.as_deref().unwrap_or_default(),
        bypass().render()
    );

    bounded(controller.close(&f.cx)).await.expect("closed");
    assert_eq!(received(&harness), ["initialize"]);
}

#[tokio::test]
async fn a_missing_login_names_both_ways() {
    let (mut f, harness) = Fixture::new(&Scenario::logged_out()).await;
    let (controller, report) = bounded(f.open(limits())).await.expect("ready");
    let login = login_steps();

    let error = check_ready(&report, &steps(&pinned(), &login)).expect_err("no login");

    assert_eq!(error.code(), ErrorCode::HarnessNotLoggedIn);
    let object = error.to_error_object();
    assert_eq!(
        commands(&object.remediation),
        [
            "pandra harness login claude-code",
            "pandra config target set NAME --harness claude-code --login api-key --secret SECRET",
            "pandra run reviewer --target NAME --headless --prompt ...",
        ]
    );
    assert_eq!(object.remediation[0].description, "sign in to Claude Code");
    assert!(object.remediation.iter().all(|step| step.needs_user));

    // A resume takes no `--target`: its steps leave out the run on the target.
    let resumed = check_ready(&report, &steps(&resume_pinned(), &login)).expect_err("no login");
    assert_eq!(
        commands(&resumed.to_error_object().remediation),
        [
            "pandra harness login claude-code",
            "pandra config target set NAME --harness claude-code --login api-key --secret SECRET",
        ]
    );

    bounded(controller.close(&f.cx)).await.expect("closed");
    assert_eq!(received(&harness), ["initialize"]);
}

#[tokio::test]
async fn invalid_credentials_fail_fast() {
    // The harness reads the interrupt after the first retry, before it reports the second,
    // and reads everything else it gets until its input closes.
    let mut scenario = Scenario::auth_retry();
    let first_retry = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["subtype"] == "api_retry"))
        .expect("a retry");
    scenario.steps.insert(first_retry + 1, expect_interrupt());
    let wait = scenario.steps.len() - 2;
    assert_eq!(scenario.steps[wait], Step::WaitSignal);
    scenario.steps.insert(wait, Step::WaitEof);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            interrupt_grace: SHORT,
            ..limits()
        })
        .await;

    let error = bounded(f.submit(&mut controller))
        .await
        .expect_err("rejected")
        .into_op_error(&steps(&pinned(), &login_steps()));
    assert_eq!(error.code(), ErrorCode::HarnessAuthenticationFailed);
    assert_eq!(error.to_error_object().origin, Origin::Harness);
    assert_eq!(received(&harness), ["initialize", "user", "interrupt"]);
}

#[tokio::test]
async fn close_waits_then_stops() {
    // The harness exits on neither the end of its input nor SIGTERM.
    let scenario = ending(
        Scenario::answer("LGTM"),
        [Step::WaitEof, Step::WaitSignal, Step::WaitSignal],
    );
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            close_grace: SHORT,
            term_grace: SHORT,
            ..limits()
        })
        .await;
    let turn = bounded(f.submit(&mut controller))
        .await
        .expect("the turn ends");

    let closing = Instant::now();
    let end = bounded(controller.close(&f.cx)).await.expect("closed");
    assert!(closing.elapsed() >= SHORT * 2, "{:?}", closing.elapsed());
    assert_eq!(end.exit, exit(ExitStatus::Signal(9)));
    assert_eq!(turn.outcome, Outcome::Completed);
}

#[tokio::test]
async fn cancellation_in_every_phase() {
    // Waiting for Ready: SIGTERM at once, which the harness needs to exit, and nothing else
    // is written to it.
    let scenario = after_initialize([Step::WaitEof, Step::WaitSignal, Step::Exit(0)]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let ack = harness.path_dir().join(INITIALIZED_ACK);
    let cancel = f.cancel.clone();
    let (opened, ()) = tokio::join!(bounded(f.open(limits())), async move {
        acknowledged(ack).await;
        cancel.cancel();
    });
    let error = opened.expect_err("stopping");
    assert_eq!(
        error.end().map(|end| end.exit),
        Some(exit(ExitStatus::Code(0)))
    );
    assert_eq!(code(error), ErrorCode::Interrupted);
    assert_eq!(received(&harness), ["initialize"]);

    // During the turn: the interrupt, then on the turn's end the input closed and SIGTERM
    // at once, both of which the harness needs to exit.
    let scenario = ending(
        Scenario::slow_until_interrupt(),
        [Step::WaitEof, Step::WaitSignal, Step::Exit(0)],
    );
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    let ack = harness.path_dir().join(PROMPT_ACK);
    let cancel = f.cancel.clone();
    let (submitted, ()) = tokio::join!(bounded(f.submit(&mut controller)), async move {
        acknowledged(ack).await;
        cancel.cancel();
    });
    let error = submitted.expect_err("stopping");
    assert_eq!(
        error.turn().map(|turn| turn.outcome),
        Some(Outcome::Interrupted)
    );
    assert_eq!(
        error.end().map(|end| end.exit),
        Some(exit(ExitStatus::Code(0)))
    );
    assert_eq!(code(error), ErrorCode::Interrupted);
    assert_eq!(received(&harness), ["initialize", "user", "interrupt"]);

    // The turn never ends: SIGTERM after the interrupt grace.
    let scenario = after_prompt([
        expect_interrupt(),
        Step::WaitEof,
        Step::WaitSignal,
        Step::Exit(0),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            interrupt_grace: SHORT,
            ..limits()
        })
        .await;
    let ack = harness.path_dir().join(PROMPT_ACK);
    let cancel = f.cancel.clone();
    let (submitted, cancelled) = tokio::join!(bounded(f.submit(&mut controller)), async move {
        acknowledged(ack).await;
        cancel.cancel();
        Instant::now()
    });
    let error = submitted.expect_err("stopping");
    assert!(cancelled.elapsed() >= SHORT, "{:?}", cancelled.elapsed());
    assert!(error.turn().is_none());
    assert_eq!(
        error.end().map(|end| end.exit),
        Some(exit(ExitStatus::Code(0)))
    );
    assert_eq!(code(error), ErrorCode::Interrupted);

    // During the close: SIGTERM at once, and no failure, since the turn completed and its
    // answer is out.
    let scenario = ending(
        Scenario::answer("LGTM"),
        [Step::WaitEof, Step::WaitSignal, Step::Exit(0)],
    );
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    bounded(f.submit(&mut controller))
        .await
        .expect("the turn ends");
    let cancel = f.cancel.clone();
    let (closed, ()) = tokio::join!(bounded(controller.close(&f.cx)), async move {
        cancel.cancel();
    });
    let end = closed.expect("a completed turn stays completed");
    assert_eq!(end.exit, exit(ExitStatus::Code(0)));
}

#[tokio::test]
async fn hard_cancel_skips_every_wait() {
    // The harness survives SIGTERM, so only SIGKILL ends it.
    let survives_term = || [Step::WaitSignal, Step::WaitSignal];

    // During the turn.
    let (mut f, harness) = Fixture::new(&after_prompt(survives_term())).await;
    let mut controller = f.ready(limits()).await;
    let ack = harness.path_dir().join(PROMPT_ACK);
    let hard = f.hard.clone();
    let (submitted, ()) = tokio::join!(bounded(f.submit(&mut controller)), async move {
        acknowledged(ack).await;
        hard.cancel();
    });
    let error = submitted.expect_err("stopping");
    assert_eq!(
        error.end().map(|end| end.exit),
        Some(exit(ExitStatus::Signal(9)))
    );
    assert_eq!(code(error), ErrorCode::Interrupted);

    // During the close.
    let scenario = ending(Scenario::answer("LGTM"), survives_term());
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    bounded(f.submit(&mut controller))
        .await
        .expect("the turn ends");
    let hard = f.hard.clone();
    let (closed, ()) = tokio::join!(bounded(controller.close(&f.cx)), async move {
        hard.cancel();
    });
    let end = closed.expect("a completed turn stays completed");
    assert_eq!(end.exit, exit(ExitStatus::Signal(9)));
}

#[tokio::test]
async fn exit_without_result() {
    for (last, code) in [
        (Step::Exit(2), 2),
        (Step::Exit(0), 1),
        (Step::KillSelf(11), 139),
    ] {
        let (mut f, _harness) = Fixture::new(&after_prompt([last.clone()])).await;
        let mut controller = f.ready(limits()).await;
        let error = bounded(f.submit(&mut controller))
            .await
            .expect_err("no result")
            .into_op_error(&steps(&pinned(), &login_steps()));
        assert_eq!(error.code(), ErrorCode::HarnessExited, "{last:?}");
        assert_eq!(error.exit_code(), code, "{last:?}");
    }
}

#[tokio::test]
async fn a_report_counts_after_a_failed_write() {
    // The harness stops reading and asks twice what the driver answers: the first answer's
    // write fails, and the second finds the input closed. Then it reports its failure to start
    // and exits.
    let mut scenario = Scenario::no_conversation();
    let Step::Emit(result) = &mut scenario.steps[1] else {
        panic!("the result: {:?}", scenario.steps);
    };
    // The fixture starts a new conversation, which has no `--resume`.
    result["result"] = json!(format!(
        "No conversation found with session ID: {CONVERSATION}"
    ));
    let ask = Step::Emit(json!({
        "type": "control_request",
        "request_id": "perm-1",
        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}},
    }));
    scenario
        .steps
        .splice(1..1, [Step::CloseStdin, ask.clone(), ask]);
    let (mut f, _harness) = Fixture::new(&scenario).await;

    let error = bounded(f.open(limits())).await.expect_err("not ready");
    assert_eq!(
        error.failure_kind(),
        Some(FailureKind::ConversationNotFound),
        "{error:?}"
    );
}

#[tokio::test]
async fn stderr_tail_is_bounded_and_escaped() {
    let noise = "0123456789".repeat(10 * 1024);
    let scenario = after_prompt([
        Step::Stderr(noise.clone()),
        Step::Stderr("\u{7}the \"end\"".to_owned()),
        Step::Exit(1),
    ]);
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;

    let error = bounded(f.submit(&mut controller))
        .await
        .expect_err("no result")
        .into_op_error(&steps(&pinned(), &login_steps()))
        .to_error_object();
    let written = format!("{noise}\n\u{7}the \"end\"\n");
    let tail = &written[written.len() - 64 * 1024..];
    assert_eq!(error.details, Some(json!({"stderr_tail": tail})));
    // The message shows only the end of it, on lines of their own: only the control character is
    // escaped.
    assert!(
        error.message.ends_with("\n  \\u{7}the \"end\""),
        "{}",
        &error.message[error.message.len() - 40..]
    );
    assert!(!error.message.contains('\u{7}'));
}

/// The message of a failure after which the harness wrote `stderr`.
fn message_after(stderr: &str) -> String {
    let end = ProcessEnd {
        exit: exit(ExitStatus::Code(1)),
        stderr_tail: stderr.to_owned(),
    };
    DriveError::ended(DriveErrorKind::AuthenticationFailed, Some(end))
        .into_op_error(&steps(&pinned(), &login_steps()))
        .to_error_object()
        .message
}

/// A rejected credential that the harness reports with its turn is said as one it retries is:
/// the cause, then the harness's reason; any other failure it reports stays a failure of the
/// harness.
#[test]
fn a_reported_rejection_says_the_credential_was_rejected() {
    let rows = [
        (
            FailureKind::AuthenticationFailed,
            "the model's API rejected the harness's credential: 401: denied",
        ),
        (FailureKind::Api, "the harness failed: 401: denied"),
    ];
    for (kind, expected) in rows {
        let failure = HarnessFailure {
            kind,
            message: "401: denied".to_owned(),
        };
        let error = DriveError::ended(DriveErrorKind::Failed(failure), None)
            .into_op_error(&steps(&pinned(), &login_steps()))
            .to_error_object();
        assert_eq!(error.message, expected, "{kind:?}");
    }
}

#[test]
fn the_message_shows_the_last_lines_of_the_error_output_without_escape_sequences() {
    let cause = "the model's API rejected the harness's credential";
    let header = "The harness's error output ends with:";
    let long = format!("{}\u{e9}{}", "a".repeat(1_000), "b".repeat(1_999));
    let rows = [
        ("nothing written", String::new(), cause.to_owned()),
        ("only blank lines and colors", "\n\u{1b}[0m\r\n  \n".to_owned(), cause.to_owned()),
        (
            "the last five lines, apart and without colors",
            "one\ntwo\n\n\u{1b}[2m2026-12-04T11:35:49Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m three\r\nfour\n\nfive\nsix\nseven\n\n".to_owned(),
            format!("{cause}\n{header}\n  2026-12-04T11:35:49Z ERROR three\n  four\n  five\n  six\n  seven"),
        ),
        (
            "escape sequences of every kind left out",
            "\u{1b}]0;title\u{7}a\u{1b}]8;;https://x.test\u{1b}\\b\u{1b}(Bc\u{1b}7d\u{1b}Pq#0\u{1b}\\e \"q\" \\ \u{1b}[1;31".to_owned(),
            format!("{cause}\n{header}\n  abcde \"q\" \\ "),
        ),
        (
            "C1 introducers and terminator",
            "a\u{9b}31mb\u{9d}0;title\u{9c}c\u{1b}]8;;https://x.test\u{9c}401 Unauthorized\u{90}q\u{1b}\\!".to_owned(),
            format!("{cause}\n{header}\n  abc401 Unauthorized!"),
        ),
        (
            "an unended string ends with its line",
            "\u{1b}]0;title\nnext".to_owned(),
            format!("{cause}\n{header}\n  next"),
        ),
        (
            "other control characters escaped",
            "a\u{7}b\u{1b}".to_owned(),
            format!("{cause}\n{header}\n  a\\u{{7}}b\\u{{1b}}"),
        ),
        (
            "the last 2,000 characters of a long line",
            format!("{long}\n"),
            format!("{cause}\n{header}\n  ...\u{e9}{}", "b".repeat(1_999)),
        ),
    ];
    for (name, stderr, expected) in rows {
        assert_eq!(message_after(&stderr), expected, "{name}");
    }
}

#[tokio::test]
async fn verbose_runs_see_the_error_output() {
    let noise = "0123456789".repeat(10 * 1024);
    let scenario = after_prompt([Step::Stderr(noise.clone()), Step::Exit(1)]);
    let options = ContextOptions {
        verbosity: 1,
        ..ContextOptions::default()
    };
    let (mut f, _harness) = Fixture::start(
        &scenario,
        Start {
            options,
            ..Start::default()
        },
    )
    .await;
    let mut controller = f.ready(limits()).await;

    bounded(f.submit(&mut controller))
        .await
        .expect_err("no result");
    let echoed: Vec<u8> = f
        .events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .filter_map(|event| match event {
            Event::HarnessStderr(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert_eq!(echoed, format!("{noise}\n").into_bytes());
}

#[tokio::test]
async fn protocol_errors_stop_the_run() {
    for (line, max_line) in [
        ("not json".to_owned(), DriverLimits::PRODUCTION.max_line),
        ("x".repeat(2048), 1024),
    ] {
        let scenario = after_initialize([Step::EmitRaw(line), Step::WaitEof, Step::Exit(0)]);
        let (mut f, _harness) = Fixture::new(&scenario).await;
        let error = bounded(f.open(DriverLimits {
            max_line,
            ..limits()
        }))
        .await
        .expect_err("broken");
        assert_eq!(code(error), ErrorCode::HarnessProtocolError, "{max_line}");
    }
}

/// Claude Code's adapter, whose local servers get a baseline of variables.
fn claude() -> &'static dyn pandra_harness::Adapter {
    crate::harness::adapter_for(pandra_protocol::HarnessKind::ClaudeCode).expect("an adapter")
}

/// Local package servers `notes` and `files`, those in `required` required, planned.
fn planned_local(required: &[&str]) -> Vec<PlannedServer> {
    use crate::run::mcp::tests::{manifest, package, plan};

    let manifest = manifest(["notes", "files"].map(|name| {
        let (name, mut server) = package(name);
        server.required = required.contains(&name.as_str());
        (name, server)
    }));
    let env = EnvVars::from_vars(Vec::<(std::ffi::OsString, std::ffi::OsString)>::new());
    // Without `npx` on `PATH` the plan also reports the runner missing, which the verdict
    // does not read.
    let plan = plan(&manifest, None, &env);
    assert_eq!(plan.servers.len(), 2, "{:?}", plan.problems);
    plan.servers
}

/// A local server that did not connect, reported or not, says it gets only a baseline of
/// variables, on a harness that gives one.
#[test]
fn a_local_server_that_did_not_connect_names_the_baseline() {
    let statuses = [status("notes", McpStatus::Failed)];

    let optional = decide_servers(&planned_local(&[]), &statuses, "/work/demo", claude());
    let required = decide_servers(
        &planned_local(&["notes"]),
        &statuses,
        "/work/demo",
        claude(),
    );

    let warnings: Vec<&str> = optional
        .warnings
        .iter()
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        warnings,
        [
            "MCP server \"files\" of /work/demo did not connect (Claude Code did not report it); a local server gets only a baseline of environment variables, not your shell's; continuing without it.",
            "MCP server \"notes\" of /work/demo did not connect (Claude Code reported: failed); a local server gets only a baseline of environment variables, not your shell's; continuing without it.",
        ]
    );
    assert_eq!(
        required
            .failure
            .expect("the required server fails the run")
            .to_error_object()
            .message,
        "required MCP server \"notes\" of /work/demo did not connect (Claude Code reported: failed); a local server gets only a baseline of environment variables, not your shell's; the prompt was not sent, so running again is safe."
    );
}

/// Remote servers `notes`, `search`, and `tasks`, those in `required` required, planned.
fn planned(required: &[&str]) -> Vec<PlannedServer> {
    use crate::run::mcp::tests::{manifest, plan, remote};

    let manifest = manifest(["notes", "search", "tasks"].map(|name| {
        let (name, mut server) = remote(name);
        server.required = required.contains(&name.as_str());
        (name, server)
    }));

    let env = EnvVars::from_vars(Vec::<(std::ffi::OsString, std::ffi::OsString)>::new());
    let plan = plan(&manifest, None, &env);
    assert!(plan.problems.is_empty(), "{:?}", plan.problems);
    plan.servers
}

fn status(name: &str, status: McpStatus) -> McpServerStatus {
    McpServerStatus {
        name: name.to_owned(),
        status,
        error: None,
    }
}

#[test]
fn decide_servers_rows() {
    let expected = planned(&["search"]);
    let statuses = [
        status("notes", McpStatus::Pending),
        status("search", McpStatus::Failed),
        status("other", McpStatus::Connected),
    ];

    let verdict = decide_servers(&expected, &statuses, "/work/demo", claude());

    let warnings: Vec<&str> = verdict
        .warnings
        .iter()
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        warnings,
        [
            "MCP server \"notes\" of /work/demo did not connect (Claude Code reported: pending); continuing without it.",
            "MCP server \"tasks\" of /work/demo did not connect (Claude Code did not report it); continuing without it.",
        ],
        "the optional servers, one not listed at all"
    );
    assert_eq!(
        verdict.warnings[0].details,
        Some(json!({
            "server": "notes",
            "status": "pending",
            "identity": ["Server:  remote (defined by the package)", "URL:     https://notes.example/mcp"],
            "required": false,
        })),
        "the identity lines for the renderer"
    );
    let failure = verdict.failure.expect("the required server fails the run");
    let object = failure.to_error_object();
    assert_eq!(object.code, ErrorCode::McpServerFailed, "the run's error");
    assert_eq!(
        object.message,
        "required MCP server \"search\" of /work/demo did not connect (Claude Code reported: failed); the prompt was not sent, so running again is safe.",
        "one required server is the message"
    );
    assert_eq!(object.issues.len(), 1, "one issue");

    let oauth = decide_servers(
        &planned(&[]),
        &[
            status("notes", McpStatus::NeedsAuth),
            status("search", McpStatus::Connected),
            status("tasks", McpStatus::Connected),
        ],
        "./demo",
        claude(),
    );
    assert_eq!(
        oauth.warnings[0].message,
        "MCP server \"notes\" of ./demo did not connect: it asks for a login (OAuth), which Pandra does not support yet; continuing without it.",
        "the OAuth sentence"
    );
    assert!(oauth.failure.is_none(), "nothing required");

    let required_oauth = decide_servers(
        &planned(&["search"]),
        &[
            status("notes", McpStatus::Connected),
            status("search", McpStatus::NeedsAuth),
            status("tasks", McpStatus::Connected),
        ],
        "./demo",
        claude(),
    );
    assert_eq!(
        required_oauth
            .failure
            .expect("the required server fails the run")
            .to_error_object()
            .message,
        "required MCP server \"search\" of ./demo did not connect: it asks for a login (OAuth), which Pandra does not support yet; the prompt was not sent, so running again is safe.",
        "the OAuth sentence for a required server"
    );
}
