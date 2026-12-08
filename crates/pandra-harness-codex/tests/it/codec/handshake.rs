//! The handshake that opens the run's thread: a new or resumed thread, the login, the effort
//! level, and the permission mode Codex reports, and the failures that end it before `Ready`.

use super::*;

/// Starts `codec` and feeds it Codex's lines of `lines` until it reports `Ready` or fails.
fn handshake(codec: &mut CodexCodec, lines: &[Recorded]) -> Seen {
    let mut seen = Seen::default();
    let mut io = CodecIo::default();
    codec.start(&mut io);
    seen.take(&mut io);
    for line in lines.iter().filter(|line| line.dir == Dir::Out) {
        codec
            .receive(line.text.as_bytes(), &mut io)
            .expect("Codex's line is read");
        seen.take(&mut io);
        let done = seen
            .events
            .iter()
            .any(|event| matches!(event, CodecEvent::Ready(_) | CodecEvent::HarnessFailed(_)));
        if done {
            break;
        }
    }
    seen
}

fn report(login: LoginReport, model: &str, effort: EffortReport) -> HarnessReport {
    HarnessReport {
        permission_mode: ModeReport::Effective(PermissionMode::Auto),
        login,
        model: Some(model.to_owned()),
        effort,
        commands: Vec::new(),
    }
}

/// The handshake's requests and notifications.
const HANDSHAKE: &[&str] = &[
    "initialize",
    "initialized",
    "account/read",
    "thread/start",
    "thread/resume",
    "model/list",
];

/// The `Conversation` and `Ready` events among `events`, in order.
fn ready_events(events: &[CodecEvent]) -> Vec<CodecEvent> {
    events
        .iter()
        .filter(|event| {
            matches!(
                event,
                CodecEvent::Conversation { .. } | CodecEvent::Ready(_)
            )
        })
        .cloned()
        .collect()
}

fn path_of(lines: &[Recorded]) -> Option<String> {
    lines
        .iter()
        .filter(|line| line.dir == Dir::Out)
        .find_map(|line| {
            line.expect_json()["result"]["thread"]["path"]
                .as_str()
                .map(str::to_owned)
        })
}

#[test]
fn a_new_thread_is_ready_in_auto_mode_with_a_login() {
    let lines = transcript("start-new");
    let mut codec = codec(new_conversation(), None, None);

    let seen = handshake(&mut codec, &lines);

    assert_eq!(seen.written, written_by_recorder(&lines, HANDSHAKE));
    assert_eq!(
        ready_events(&seen.events),
        vec![
            CodecEvent::Conversation {
                id: thread_id(&lines),
                path: path_of(&lines),
            },
            CodecEvent::Ready(report(
                LoginReport::Present,
                "gpt-6.1-sol",
                EffortReport::NotRequested
            )),
        ]
    );
}

#[test]
fn a_resumed_thread_keeps_its_id() {
    let lines = transcript("start-resume");
    let thread = thread_id(&lines);
    let resume = ConversationStart::Resume {
        session: session(),
        native: thread.clone(),
    };
    let mut codec = codec(resume, None, None);

    let seen = handshake(&mut codec, &lines);

    let written = written_by_recorder(&lines, HANDSHAKE);
    assert_eq!(seen.written, written);
    assert_eq!(
        written[3]["params"]["threadId"],
        Value::from(thread.clone())
    );
    assert_eq!(written[3]["params"]["excludeTurns"], Value::Bool(true));
    let conversation = ready_events(&seen.events).into_iter().next();
    assert_eq!(
        conversation,
        Some(CodecEvent::Conversation {
            id: thread,
            path: path_of(&lines),
        })
    );
}

#[test]
fn a_resume_asks_for_the_runs_model() {
    let lines = transcript("start-resume");
    let resume = ConversationStart::Resume {
        session: session(),
        native: thread_id(&lines),
    };
    let mut codec = codec(resume, Some("gpt-other"), None);

    let seen = handshake(&mut codec, &lines);

    let resumed = seen
        .written
        .iter()
        .find(|line| line["method"] == "thread/resume")
        .expect("thread/resume");
    assert_eq!(resumed["params"]["model"], "gpt-other");
}

#[test]
fn a_resume_carries_the_threads_configuration() {
    let lines = transcript("start-resume");
    let config = json!({
        "mcp_servers": {
            "files": {
                "command": "/usr/bin/npx",
                "args": ["-y", "files-server@1.0.0"],
                "env": {"MODE": "read-only"},
                "env_vars": ["TOKEN"],
                "startup_timeout_sec": 30.0,
            },
        },
        "model_providers.corp.query_params": {"api-version": "2025-01"},
    });
    let resume = ConversationStart::Resume {
        session: session(),
        native: thread_id(&lines),
    };
    let mut codec = CodexCodec::new(CodecStart {
        thread_config: config.as_object().expect("an object").clone(),
        ..CodecStart::new(resume, PermissionMode::Auto)
    });

    let seen = handshake(&mut codec, &lines);

    // The recorded request, which carried no configuration, with the run's configuration.
    let mut expected = written_by_recorder(&lines, &["thread/resume"])
        .pop()
        .expect("the recorded thread/resume");
    expected["params"]["config"] = config;
    let resumed = seen
        .written
        .iter()
        .find(|line| line["method"] == "thread/resume")
        .expect("thread/resume");
    assert_eq!(resumed, &expected);
}

/// In a guest, `auto` opens the thread with network for its commands, which the VM's rules bound,
/// and a thread that reports a workspace-write sandbox with network is still `auto`.
#[test]
fn a_guest_auto_thread_has_network() {
    let lines: Vec<Recorded> = transcript("start-new")
        .into_iter()
        .map(|line| {
            edited_answer(line, |answer| {
                answer["sandbox"]["networkAccess"] = json!(true);
            })
        })
        .collect();
    let mut codec = CodexCodec::new(CodecStart {
        place: LaunchPlace::Guest,
        ..CodecStart::new(new_conversation(), PermissionMode::Auto)
    });

    let seen = handshake(&mut codec, &lines);

    // The recorded request, which carried no configuration, with the network's key.
    let mut expected = written_by_recorder(&lines, &["thread/start"])
        .pop()
        .expect("the recorded thread/start");
    expected["params"]["config"] = json!({"sandbox_workspace_write.network_access": true});
    let started = seen
        .written
        .iter()
        .find(|line| line["method"] == "thread/start")
        .expect("thread/start");
    assert_eq!(started, &expected);
    let mode = seen.events.iter().find_map(|event| match event {
        CodecEvent::Ready(report) => Some(report.permission_mode.clone()),
        _ => None,
    });
    assert_eq!(mode, Some(ModeReport::Effective(PermissionMode::Auto)));
}

#[test]
fn logins_are_reported_three_ways() {
    let rows = [
        ("start-new", LoginReport::Present),
        ("no-login", LoginReport::Absent),
        ("custom-provider", LoginReport::Unknown),
    ];
    for (name, want) in rows {
        let lines = transcript(name);
        let mut codec = codec(new_conversation(), None, None);

        let seen = handshake(&mut codec, &lines);

        let login = seen.events.iter().find_map(|event| match event {
            CodecEvent::Ready(report) => Some(report.login),
            _ => None,
        });
        assert_eq!(login, Some(want), "{name}");
    }
}

#[test]
fn an_effort_is_applied_or_adjusted_to_the_nearest_level() {
    // gpt-5.5 lists low to xhigh.
    let rows = [
        (
            "missing",
            Effort::Max,
            EffortReport::Adjusted {
                requested: Effort::Max,
                applied: Some("xhigh".to_owned()),
                levels: ["low", "medium", "high", "xhigh"]
                    .map(str::to_owned)
                    .to_vec(),
            },
        ),
        ("listed", Effort::High, EffortReport::Applied(Effort::High)),
    ];
    for (name, requested, want) in rows {
        let lines = transcript("effort");
        let mut codec = codec(new_conversation(), Some("gpt-5.5"), Some(requested));

        let seen = handshake(&mut codec, &lines);

        assert_eq!(
            seen.written,
            written_by_recorder(&lines, HANDSHAKE),
            "{name}"
        );
        let ready = seen.events.iter().find_map(|event| match event {
            CodecEvent::Ready(report) => Some(report.effort.clone()),
            _ => None,
        });
        assert_eq!(ready, Some(want), "{name}");
    }
}

#[test]
fn a_prompt_before_the_handshake_ends_is_refused_unwritten() {
    // The run asks for the models once the thread opened, and is ready only on their answer.
    let lines = transcript("effort");
    let opened = lines
        .iter()
        .position(|line| line.dir == Dir::Out && line.expect_json()["result"]["thread"].is_object())
        .expect("the thread's answer");
    let mut codec = codec(new_conversation(), Some("gpt-5.5"), Some(Effort::High));
    handshake(&mut codec, &lines[..=opened]);

    let mut io = CodecIo::default();
    let submitted = codec.submit(&submission(4), "Say hi", &mut io);

    assert_eq!(submitted, Err(CodecError::OutOfOrder));
    assert!(io.take_lines().is_empty(), "nothing written");
}

#[test]
fn the_mode_is_what_codex_reports() {
    let rows = [
        // Codex echoes auto's settings: a bypass asked for is not in effect.
        ("start-new", PermissionMode::Bypass, PermissionMode::Auto),
        (
            "start-bypass",
            PermissionMode::Bypass,
            PermissionMode::Bypass,
        ),
        (
            "start-read-only",
            PermissionMode::ReadOnly,
            PermissionMode::ReadOnly,
        ),
    ];
    for (name, asked, reported) in rows {
        let lines = transcript(name);
        let mut codec = codec_in(asked, new_conversation(), None, None);

        let seen = handshake(&mut codec, &lines);

        // A transcript recorded in the mode asked for holds what the codec writes for it.
        if asked == reported {
            assert_eq!(
                seen.written,
                written_by_recorder(&lines, HANDSHAKE),
                "{name}"
            );
        }
        let mode = seen.events.iter().find_map(|event| match event {
            CodecEvent::Ready(report) => Some(report.permission_mode.clone()),
            _ => None,
        });
        assert_eq!(mode, Some(ModeReport::Effective(reported)), "{name}");
    }
}

#[test]
fn read_only_is_only_never_in_a_read_only_sandbox_without_network() {
    let rows: [(&str, AnswerEdit, &str); 3] = [
        (
            "network access",
            |answer| answer["sandbox"]["networkAccess"] = json!(true),
            r#"approval policy "never", reviewer "user", sandbox readOnly with network"#,
        ),
        (
            "no network setting",
            |answer| {
                answer["sandbox"]
                    .as_object_mut()
                    .expect("a sandbox")
                    .remove("networkAccess");
            },
            r#"approval policy "never", reviewer "user", sandbox readOnly without a network setting"#,
        ),
        (
            "approvals on request",
            |answer| answer["approvalPolicy"] = json!("on-request"),
            r#"approval policy "on-request", reviewer "user", sandbox readOnly"#,
        ),
    ];
    for (name, edit, text) in rows {
        let lines: Vec<Recorded> = transcript("start-read-only")
            .into_iter()
            .map(|line| edited_answer(line, edit))
            .collect();
        let mut codec = codec_in(PermissionMode::ReadOnly, new_conversation(), None, None);

        let seen = handshake(&mut codec, &lines);

        let mode = seen.events.iter().find_map(|event| match event {
            CodecEvent::Ready(report) => Some(report.permission_mode.clone()),
            _ => None,
        });
        assert_eq!(mode, Some(ModeReport::Other(text.to_owned())), "{name}");
    }
}

/// A change to a thread-open answer.
type AnswerEdit = fn(&mut Value);

/// `line` with `edit` applied to its thread-open answer; any other line as it is.
fn edited_answer(line: Recorded, edit: AnswerEdit) -> Recorded {
    let mut message = line.expect_json();
    let Some(result) = message
        .get_mut("result")
        .filter(|result| result.get("thread").is_some())
    else {
        return line;
    };
    edit(result);
    Recorded {
        dir: line.dir,
        text: message.to_string(),
    }
}

/// The failure the codec reports for `name`'s handshake, before any `Ready`.
fn handshake_failure(name: &str, conversation: ConversationStart) -> Option<HarnessFailure> {
    let lines = transcript(name);
    let mut codec = codec(conversation, None, None);
    let seen = handshake(&mut codec, &lines);
    assert!(
        !seen
            .events
            .iter()
            .any(|event| matches!(event, CodecEvent::Ready(_))),
        "{name}: no Ready"
    );
    seen.events.iter().find_map(|event| match event {
        CodecEvent::HarnessFailed(failure) => Some(failure.clone()),
        _ => None,
    })
}

/// A resume of the thread the transcript `name` resumed.
fn resume_of(name: &str) -> ConversationStart {
    let lines = transcript(name);
    let native = lines
        .iter()
        .filter(|line| line.dir == Dir::In)
        .find_map(|line| {
            line.expect_json()["params"]["threadId"]
                .as_str()
                .map(str::to_owned)
        })
        .expect("the transcript resumes a thread");
    ConversationStart::Resume {
        session: session(),
        native,
    }
}

#[test]
fn a_missing_rollout_is_conversation_not_found() {
    let failure = handshake_failure("no-rollout", resume_of("no-rollout"));

    assert_eq!(
        failure.map(|f| f.kind),
        Some(FailureKind::ConversationNotFound)
    );
}

#[test]
fn a_provider_mismatch_fails_the_resume() {
    let failure = handshake_failure("provider-mismatch", resume_of("provider-mismatch"));

    assert_eq!(failure.map(|f| f.kind), Some(FailureKind::ProviderMismatch));
}
