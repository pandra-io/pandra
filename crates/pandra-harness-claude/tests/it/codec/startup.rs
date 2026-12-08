//! The start of a run before its first prompt: a resumed conversation, the effort, the output
//! schema, the login, and the permission mode.

use super::*;

/// The conversation `resume-02` resumed and `resume-09` looked for in another configuration
/// directory.
const RESUMED: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

/// The conversation `err-05` and `resume-unknown-initialize` tried to resume, which never existed.
const UNKNOWN: &str = "99999999-8888-4777-8666-555555555555";

/// A resume whose conversation Claude Code does not have ends in a `result` before any turn,
/// whether the prompt was written at once (`err-05`, `resume-09`) or `initialize` was sent first
/// and never answered (`resume-unknown-initialize`): a startup failure, no `Ready`, no turn, and
/// nothing persisted.
#[test]
fn missing_conversations_fail_at_startup() {
    let rows: [(&str, &str, &[SubmissionId]); 3] = [
        ("err-05-resume-unknown-id", UNKNOWN, &[]),
        ("resume-09-other-config-dir", RESUMED, &[]),
        ("resume-unknown-initialize", UNKNOWN, &[]),
    ];
    for (name, session, submissions) in rows {
        let replay = replay(&mut codec(session), &transcript(name), submissions);
        assert_eq!(
            replay.events,
            [CodecEvent::HarnessFailed(HarnessFailure {
                kind: FailureKind::ConversationNotFound,
                message: format!("No conversation found with session ID: {session}"),
            })],
            "{name}"
        );
    }
}

/// The codec of a resume launch checks `system/init` against the resumed conversation, and the
/// turn runs as in a new one.
#[test]
fn resume_checks_the_conversation() {
    let env = EnvVars::from_vars(Vec::<(OsString, OsString)>::new());
    let host_files = BTreeMap::new();
    let (_, mut codec) = ClaudeCode::new()
        .launch(&LaunchInput {
            conversation: ConversationStart::Resume {
                session: SessionId::from_random_bytes([0x11; 16]),
                native: RESUMED.to_owned(),
            },
            ..crate::new_session(PermissionMode::Auto, &env, &host_files)
        })
        .expect("a resume launches")
        .into_driven()
        .expect("a driven launch");
    let ours = SubmissionId::from_random_bytes([0xaa; 16]);
    let replay = replay(codec.as_mut(), &transcript("resume-02-same-dir"), &[ours]);
    assert_eq!(
        replay.events.first(),
        Some(&CodecEvent::Conversation {
            id: RESUMED.to_owned(),
            path: None,
        })
    );
    let ends = replay.turn_ends();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].outcome, Outcome::Completed);
    assert_eq!(ends[0].answer.as_deref(), Some("OK"));
}

/// With an effort, `start` writes `initialize` and `get_settings`, and the readiness report
/// waits for both: `applied.effort` equal to the level asked for confirms it (Sonnet), `null`
/// (Haiku, which has no effort levels) is a level adjusted to none.
#[test]
fn effort_is_confirmed_before_ready() {
    let rows = [
        (
            "followup-04-real-sonnet-auto-effort",
            ModeReport::Effective(PermissionMode::Auto),
            EffortReport::Applied(Effort::Low),
        ),
        (
            "followup-03-real-haiku-auto-effort",
            ModeReport::Other("default".to_owned()),
            EffortReport::Adjusted {
                requested: Effort::Low,
                applied: None,
                levels: Vec::new(),
            },
        ),
    ];
    for (name, mode, effort) in rows {
        let lines = transcript(name);
        let started = replay(
            &mut codec_with(MOCK_01_SESSION, Some(Effort::Low), None),
            &lines[..2],
            &[],
        );
        assert_eq!(
            started.written,
            [
                initialize_line(None),
                json!({"type": "control_request", "request_id": "pandra-2", "request": {"subtype": "get_settings"}}),
            ],
            "{name}"
        );
        assert!(
            started.events.is_empty(),
            "{name}: not ready before the settings arrive: {:?}",
            started.events
        );
        let settled = replay(
            &mut codec_with(MOCK_01_SESSION, Some(Effort::Low), None),
            &lines[..4],
            &[],
        );
        assert_eq!(
            settled.events,
            [CodecEvent::Ready(HarnessReport {
                permission_mode: mode,
                login: LoginReport::Present,
                model: None,
                effort,
                commands: Vec::new(),
            })],
            "{name}"
        );
    }
}

/// An `error` reply to `initialize` or `get_settings` is a failure to start, with Claude Code's
/// reason, instead of a wait for the readiness timeout. No recording shows one for `initialize`
/// yet: the replies are written by hand in the shape of the recorded `set_permission_mode` error
/// of `followup-03`.
#[test]
fn refused_startup_requests_fail() {
    let lines = transcript("followup-04-real-sonnet-auto-effort");
    let refusal = |request_id: &str, error: Value| {
        Recorded {
        dir: Dir::Out,
        text: json!({"type": "control_response", "response": {"subtype": "error", "request_id": request_id, "error": error}})
            .to_string(),
    }
    };
    let rows = [(
        "initialize",
        vec![
            lines[0].clone(),
            refusal(
                "p-init",
                json!("Invalid JSON schema: pattern \"(\" is not a regex"),
            ),
        ],
        "Claude Code refused the startup request: Invalid JSON schema: pattern \"(\" is not a regex",
    )];
    for (name, lines, message) in rows {
        let replay = replay(
            &mut codec_with(MOCK_01_SESSION, Some(Effort::Low), None),
            &lines,
            &[],
        );
        assert_eq!(
            replay.events,
            [CodecEvent::HarnessFailed(HarnessFailure {
                kind: FailureKind::Other,
                message: message.to_owned(),
            })],
            "{name}"
        );
    }
}

/// The schema goes in the `initialize` request's `jsonSchema`, where Claude Code has no
/// argument-length limit, and the recording shows it enforced: the answer comes back structured.
#[test]
fn schema_travels_in_initialize() {
    let schema = json!({"type": "object", "properties": {"n": {"type": "integer", "minimum": 5}}, "required": ["n"]});
    let mut io = CodecIo::default();
    codec_with(MOCK_01_SESSION, None, Some(schema.clone())).start(&mut io);
    let lines: Vec<String> = io
        .take_lines()
        .into_iter()
        .map(|line| String::from_utf8(line).expect("UTF-8"))
        .collect();
    assert_eq!(
        lines,
        [format!(
            r#"{{"type":"control_request","request_id":"pandra-1","request":{{"subtype":"initialize","hooks":{{"PreToolUse":[{{"hookCallbackIds":["pandra-structured-output"],"matcher":"StructuredOutput"}}]}},"jsonSchema":{schema}}}}}"#
        )]
    );

    let ours = SubmissionId::from_random_bytes([0x99; 16]);
    let replay = replay(
        &mut codec_with(
            "5dc4e50a-bc66-4c46-a251-c4098f0a9362",
            None,
            Some(schema.clone()),
        ),
        &transcript("schema-initialize"),
        &[ours],
    );
    assert_eq!(replay.written[0], initialize_line(Some(&schema)));
    let ends = replay.turn_ends();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].outcome, Outcome::Completed);
    assert_eq!(ends[0].structured, Some(json!({"n": 7})));
}

#[test]
fn login_from_initialize() {
    // A key Claude Code has not tried yet is present: presence says nothing about validity.
    // A claude.ai login whose account Claude Code has not cached, as in a Claude Code cloud
    // session, shows its subscription and no email or token source.
    let rows = [
        ("2.1.285", "init-no-credentials", LoginReport::Absent),
        ("2.1.285", "init-invalid-key", LoginReport::Present),
        ("2.1.285", "mock-01-oneshot-multiturn", LoginReport::Present),
        (
            "2.1.285",
            "followup-03-real-haiku-auto-effort",
            LoginReport::Present,
        ),
        ("2.1.326", "init-remote-oauth-token", LoginReport::Present),
    ];
    for (version, name, login) in rows {
        let lines = transcript_of(version, name);
        let replay = replay(&mut codec(MOCK_01_SESSION), &lines[..2], &[]);
        assert_eq!(replay.ready().login, login, "{name}");
    }

    // The rule for accounts no transcript shows. A signed-out report says `tokenSource: none`;
    // a login from an Anthropic profile (`ANTHROPIC_PROFILE`) names no source at all.
    let lines = transcript("mock-01-oneshot-multiturn");
    let rows = [
        (json!({"apiProvider": "firstParty"}), LoginReport::Present),
        (
            json!({"subscriptionType": "Claude API", "apiProvider": "firstParty", "tokenSource": "none"}),
            LoginReport::Present,
        ),
        (
            json!({"apiProvider": "bedrock", "apiKeySource": "none", "tokenSource": "none"}),
            LoginReport::Present,
        ),
        (Value::Null, LoginReport::Unknown),
    ];
    for (account, login) in rows {
        let response = Recorded {
            dir: Dir::Out,
            text: edited(&lines[1].text, |message| {
                message["response"]["response"]["account"] = account.clone();
            }),
        };
        let replay = replay(
            &mut codec(MOCK_01_SESSION),
            &[lines[0].clone(), response],
            &[],
        );
        assert_eq!(replay.ready().login, login, "{account}");
    }
}

#[test]
fn mode_mismatch_is_reported() {
    let rows = [
        (
            "followup-01-mock-haiku-auto-effort",
            ModeReport::Other("default".to_owned()),
        ),
        (
            "followup-02-mock-sonnet-auto-effort",
            ModeReport::Effective(PermissionMode::Auto),
        ),
    ];
    for (name, mode) in rows {
        let replay = replay(&mut codec(MOCK_01_SESSION), &transcript(name), &[]);
        assert_eq!(
            replay.events,
            [CodecEvent::Ready(HarnessReport {
                permission_mode: mode,
                login: LoginReport::Present,
                model: None,
                effort: EffortReport::NotRequested,
                commands: Vec::new(),
            })],
            "{name}"
        );
    }

    let sonnet = transcript("followup-02-mock-sonnet-auto-effort");
    let bypass = Recorded {
        dir: Dir::Out,
        text: edited(&sonnet[1].text, |message| {
            message["response"]["response"]["current_permission_mode"] = json!("bypassPermissions");
        }),
    };
    let bypassed = replay(
        &mut codec(MOCK_01_SESSION),
        &[sonnet[0].clone(), bypass],
        &[],
    );
    assert_eq!(
        bypassed.ready().permission_mode,
        ModeReport::Effective(PermissionMode::Bypass)
    );

    let dont_ask = Recorded {
        dir: Dir::Out,
        text: edited(&sonnet[1].text, |message| {
            message["response"]["response"]["current_permission_mode"] = json!("dontAsk");
        }),
    };
    let read_only = replay(
        &mut codec(MOCK_01_SESSION),
        &[sonnet[0].clone(), dont_ask],
        &[],
    );
    assert_eq!(
        read_only.ready().permission_mode,
        ModeReport::Effective(PermissionMode::ReadOnly)
    );
}
