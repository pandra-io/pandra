//! The check verdict's schema and the event stream of `pandra quest run`.

use std::path::{Path, PathBuf};

use pandra_protocol::{
    ConversationUpdate, ErrorCode, ErrorObject, Event, EventDetail, FinalAnswer, Finding,
    HarnessKind, Issue, IssueCode, Origin, Outcome, Phase, ProfileInUse, QuestEvent, QuestLogLine,
    QuestLogVersion, QuestNotice, QuestOutcome, QuestResult, QuestStarted, RecordedQuestEvent,
    RunResult, SessionStarted, Timestamp, ToolKind, ToolStatus, Usage, Verdict, verdict_schema,
};
use serde_json::{Value, json};

/// The verdict schema is the first JSON block under the checks page's `## Give a check a schema of
/// its own` heading, read at test time so the two cannot drift.
#[test]
fn verdict_schema_is_the_guide_s_block() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/quests/checks.md");
    let text = std::fs::read_to_string(page).expect("read the checks page");
    let (_, section) = text
        .split_once("\n## Give a check a schema of its own\n")
        .expect("the page has the section");
    let (_, block) = section
        .split_once("```json\n")
        .expect("the section has a JSON block");
    let (block, _) = block.split_once("```").expect("the JSON block is closed");
    let written: Value = serde_json::from_str(block).expect("the block is JSON");
    assert_eq!(verdict_schema(), written);
}

/// A check's own schema may hold other fields beside the verdict's, and JSON Schema takes `1.0`
/// as the integer 1, so the verdict reads it.
#[test]
fn a_priority_written_as_a_whole_float_reads_as_an_integer() {
    let output =
        json!({"approved": false, "findings": [{"priority": 1.0, "message": "m"}], "rule": "r"});
    let verdict: Verdict = serde_json::from_value(output).expect("a verdict");
    assert_eq!(
        verdict,
        Verdict {
            approved: false,
            findings: vec![Finding {
                priority: 1,
                message: "m".to_owned(),
            }],
        }
    );
    let fractional = json!({"approved": false, "findings": [{"priority": 1.5, "message": "m"}]});
    assert!(serde_json::from_value::<Verdict>(fractional).is_err());
}

fn session_id() -> pandra_protocol::SessionId {
    "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6"
        .parse()
        .expect("a valid ID")
}

fn usage() -> Usage {
    Usage {
        input_tokens: Some(18_432),
        output_tokens: None,
        cached_input_tokens: Some(15_360),
        cost_usd: Some(0.0421),
    }
}

fn stepped(step: &str, event: Event) -> Event {
    Event::Step {
        step: step.to_owned(),
        event: Box::new(event),
    }
}

fn error() -> ErrorObject {
    ErrorObject {
        code: ErrorCode::QuestChecksFailed,
        origin: Origin::Pandra,
        message: "m".to_owned(),
        issues: Vec::new(),
        details: None,
        remediation: Vec::new(),
    }
}

/// Each event and its line, written by hand from the quest output of the quest specification;
/// `None` when the stream has no line for it.
#[test]
#[expect(clippy::too_many_lines, reason = "one table with a row per event")]
fn events_project_to_their_lines() {
    let session = SessionStarted {
        network: None,
        session_id: session_id(),
        run_id: Some(
            "4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b"
                .parse()
                .expect("a run ID"),
        ),
        name: None,
        agent: "ghcr.io/acme/reviewer".to_owned(),
        package_digest: "sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67"
            .parse()
            .expect("a valid digest"),
        harness: HarnessKind::ClaudeCode,
        workspace: "/home/me/app".to_owned(),
        backend: pandra_protocol::Backend::Host,
    };
    let warning = Issue {
        code: IssueCode::PermissionDenied,
        message: "w".to_owned(),
        details: None,
    };
    let message = ConversationUpdate::AgentMessage {
        text: "hi".to_owned(),
    };
    let output = ConversationUpdate::Output {
        text: "   Compiling pandra".to_owned(),
    };
    let answer = FinalAnswer {
        text: None,
        data: Some(json!({ "size": "small" })),
    };
    let id = "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6";
    let result = RunResult {
        refused_beyond_limit: 0,
        session_id: Some(session_id()),
        outcome: Outcome::Completed,
        exit_code: 0,
        usage: usage(),
        skills: None,
    };
    let ended = QuestResult {
        quest_id: Some(id.parse().expect("a valid ID")),
        outcome: QuestOutcome::Failed,
        exit_code: 1,
        usage: usage(),
    };
    let waiting = QuestResult {
        outcome: QuestOutcome::InputRequired,
        exit_code: 0,
        ..ended
    };
    let verdict = Verdict {
        approved: true,
        findings: Vec::new(),
    };
    let usage_line = r#""usage":{"input_tokens":18432,"output_tokens":null,"cached_input_tokens":15360,"cost_usd":0.0421}"#;
    let rows: Vec<(&str, Event, EventDetail, Option<String>)> = vec![
        (
            "a step starts",
            Event::Quest(QuestNotice::RunStarted {
                step: "implement".to_owned(),
                check_of: None,
                member: Some("implementer".to_owned()),
                run: None,
                turn: 2,
            }),
            EventDetail::Default,
            Some(r#"{"type":"step","step":"implement","check_of":null,"member":"implementer","run":null,"turn":2}"#.to_owned()),
        ),
        (
            "a check starts",
            Event::Quest(QuestNotice::RunStarted {
                step: "code".to_owned(),
                check_of: Some("implement".to_owned()),
                member: Some("code-reviewer".to_owned()),
                run: None,
                turn: 1,
            }),
            EventDetail::Default,
            Some(r#"{"type":"step","step":"code","check_of":"implement","member":"code-reviewer","run":null,"turn":1}"#.to_owned()),
        ),
        (
            "a command check starts",
            Event::Quest(QuestNotice::RunStarted {
                step: "tests".to_owned(),
                check_of: Some("implement".to_owned()),
                member: None,
                run: Some("cargo test\n".to_owned()),
                turn: 1,
            }),
            EventDetail::Default,
            Some(r#"{"type":"step","step":"tests","check_of":"implement","member":null,"run":"cargo test\n","turn":1}"#.to_owned()),
        ),
        (
            "the quest gets its ID",
            Event::Quest(QuestNotice::Identified(QuestStarted {
                name: "change".to_owned(),
                id: id.parse().expect("a valid ID"),
                attempt: 1,
                workspace: "/home/me/app".to_owned(),
            })),
            EventDetail::Default,
            Some(format!(r#"{{"type":"quest","name":"change","id":"{id}","attempt":1,"workspace":"/home/me/app"}}"#)),
        ),
        (
            "a run's session",
            stepped(
                "implement",
                Event::Session {
                    started: session,
                    package_name: "reviewer".to_owned(),
                },
            ),
            EventDetail::Default,
            Some(format!(r#"{{"type":"session","step":"implement","session_id":"{id}","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","name":null,"agent":"ghcr.io/acme/reviewer","package_digest":"sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67","harness":"claude-code","workspace":"/home/me/app","backend":"host","network":null}}"#)),
        ),
        (
            "a run's progress",
            stepped(
                "implement",
                Event::Progress {
                    phase: Phase::Running,
                    subject: Some("implementer".to_owned()),
                },
            ),
            EventDetail::Default,
            Some(r#"{"type":"progress","step":"implement","phase":"running"}"#.to_owned()),
        ),
        (
            "the quest's progress",
            Event::Progress {
                phase: Phase::Fetching,
                subject: None,
            },
            EventDetail::Default,
            Some(r#"{"type":"progress","step":null,"phase":"fetching"}"#.to_owned()),
        ),
        (
            "a run's warning",
            stepped("code", Event::Warning(warning.clone())),
            EventDetail::Default,
            Some(r#"{"type":"warning","step":"code","code":"permission_denied","message":"w","details":null}"#.to_owned()),
        ),
        (
            "the quest's warning",
            Event::Warning(warning),
            EventDetail::Default,
            Some(r#"{"type":"warning","step":null,"code":"permission_denied","message":"w","details":null}"#.to_owned()),
        ),
        (
            "activity by default",
            stepped("implement", Event::Activity(message.clone())),
            EventDetail::Default,
            None,
        ),
        (
            "activity with --events activity",
            stepped("implement", Event::Activity(message)),
            EventDetail::Activity,
            Some(r#"{"type":"activity","step":"implement","update":"agent_message","text":"hi","tool_call_id":null,"title":null,"kind":null,"status":null,"entries":null}"#.to_owned()),
        ),
        (
            "a command's line by default",
            stepped("tests", Event::Activity(output.clone())),
            EventDetail::Default,
            None,
        ),
        (
            "a command's line with --events activity",
            stepped("tests", Event::Activity(output)),
            EventDetail::Activity,
            Some(r#"{"type":"activity","step":"tests","update":"output","text":"   Compiling pandra","tool_call_id":null,"title":null,"kind":null,"status":null,"entries":null}"#.to_owned()),
        ),
        (
            "a tool call keeps no input",
            stepped(
                "implement",
                Event::Activity(ConversationUpdate::ToolCall {
                    id: "toolu_01".to_owned(),
                    title: "Bash".to_owned(),
                    kind: ToolKind::Execute,
                    status: ToolStatus::Pending,
                    input: Some(json!({ "command": "rm -rf x" })),
                }),
            ),
            EventDetail::Activity,
            Some(r#"{"type":"activity","step":"implement","update":"tool_call","text":null,"tool_call_id":"toolu_01","title":"Bash","kind":"execute","status":"pending","entries":null}"#.to_owned()),
        ),
        (
            "a run's answer",
            stepped("triage", Event::Answer(answer.clone())),
            EventDetail::Default,
            Some(r#"{"type":"answer","step":"triage","text":null,"data":{"size":"small"}}"#.to_owned()),
        ),
        (
            "the quest's answer",
            Event::Answer(answer),
            EventDetail::Default,
            Some(r#"{"type":"answer","step":null,"text":null,"data":{"size":"small"}}"#.to_owned()),
        ),
        (
            "a run's error",
            stepped("code", Event::Error(error())),
            EventDetail::Default,
            Some(r#"{"type":"error","step":"code","code":"quest_checks_failed","origin":"pandra","message":"m","issues":[],"details":null,"remediation":[]}"#.to_owned()),
        ),
        (
            "the quest's error",
            Event::Error(error()),
            EventDetail::Default,
            Some(r#"{"type":"error","step":null,"code":"quest_checks_failed","origin":"pandra","message":"m","issues":[],"details":null,"remediation":[]}"#.to_owned()),
        ),
        (
            "a run's result is its step's result",
            stepped("implement", Event::Result(result)),
            EventDetail::Default,
            Some(format!(r#"{{"type":"step_result","step":"implement","session_id":"{id}","outcome":"completed","exit_code":0,{usage_line},"skills":null,"refused_beyond_limit":0}}"#)),
        ),
        (
            "a next",
            Event::Quest(QuestNotice::Next {
                step: "triage".to_owned(),
                to: "end".to_owned(),
            }),
            EventDetail::Default,
            Some(r#"{"type":"next","step":"triage","to":"end"}"#.to_owned()),
        ),
        (
            "a step asks the user",
            Event::Quest(QuestNotice::AskedUser {
                step: "plan".to_owned(),
            }),
            EventDetail::Default,
            Some(r#"{"type":"ask_user","step":"plan"}"#.to_owned()),
        ),
        (
            "the quest waits for the user",
            Event::Quest(QuestNotice::Ended(waiting)),
            EventDetail::Default,
            Some(format!(r#"{{"type":"result","quest_id":"{id}","outcome":"input_required","exit_code":0,{usage_line}}}"#)),
        ),
        (
            "the quest ends",
            Event::Quest(QuestNotice::Ended(ended)),
            EventDetail::Default,
            Some(format!(r#"{{"type":"result","quest_id":"{id}","outcome":"failed","exit_code":1,{usage_line}}}"#)),
        ),
        (
            "the quest starts",
            Event::Quest(QuestNotice::Started {
                quest: "change".to_owned(),
                steps: 2,
                checks: 2,
                guild: PathBuf::from("/home/me/app/pandra-guild.toml"),
                profile: ProfileInUse::Named("cross-review".to_owned()),
            }),
            EventDetail::Activity,
            None,
        ),
        (
            "a verdict",
            Event::Quest(QuestNotice::Verdict {
                step: "implement".to_owned(),
                check: "code".to_owned(),
                verdict,
                exit_status: Some(101),
            }),
            EventDetail::Activity,
            None,
        ),
        (
            "a resumed attempt says where it continues",
            Event::Quest(QuestNotice::Resumed {
                attempt: 2,
                step: "implement".to_owned(),
            }),
            EventDetail::Activity,
            None,
        ),
        (
            "a step sent back",
            Event::Quest(QuestNotice::SentBack {
                step: "implement".to_owned(),
                count: 1,
                max: 3,
            }),
            EventDetail::Activity,
            None,
        ),
        (
            "a run's notice",
            stepped("implement", Event::Notice(vec!["n".to_owned()])),
            EventDetail::Activity,
            None,
        ),
        (
            "a transfer",
            stepped(
                "implement",
                Event::Transfer {
                    received: 1,
                    total: None,
                },
            ),
            EventDetail::Activity,
            None,
        ),
        (
            "a run's wait for background work",
            stepped("implement", Event::BackgroundWait),
            EventDetail::Activity,
            None,
        ),
    ];
    for (name, event, detail, want) in &rows {
        let got = QuestEvent::project(event, *detail)
            .map(|line| serde_json::to_value(line).expect("an event serializes"));
        let want = want
            .as_deref()
            .map(|line| serde_json::from_str::<Value>(line).expect("a line is JSON"));
        assert_eq!(got, want, "{name}");
    }
    // Every line the stream carries matches the published schema.
    let schemas = pandra_protocol::schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(name, _)| *name == "quest-event.schema.json")
        .expect("quest-event is a published schema");
    let validator = jsonschema::validator_for(schema).expect("the schema compiles");
    let version = r#"{"type":"version","schema_version":"1.0"}"#;
    for line in rows
        .iter()
        .filter_map(|(_, _, _, want)| want.as_deref())
        .chain([version])
    {
        let instance: Value = serde_json::from_str(line).expect("a line is JSON");
        let errors: Vec<String> = validator
            .iter_errors(&instance)
            .map(|error| error.to_string())
            .collect();
        assert!(errors.is_empty(), "{line}: {errors:?}");
    }
}

/// A line an earlier Pandra kept, without the fields it did not have, reads back with their
/// defaults and is written again with them.
#[test]
fn a_quest_event_without_newer_fields_reads_back() {
    let rows = [
        (
            "session without backend and network",
            r#"{"type":"session","step":"implement","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","name":null,"agent":"ghcr.io/acme/reviewer","package_digest":"sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67","harness":"claude-code","workspace":"/home/me/app","recorded_at":"2026-11-19T06:10:03Z"}"#,
            r#"{"type":"session","step":"implement","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","name":null,"agent":"ghcr.io/acme/reviewer","package_digest":"sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67","harness":"claude-code","workspace":"/home/me/app","backend":"host","network":null,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        ),
        (
            "step_result without refused_beyond_limit",
            r#"{"type":"step_result","step":"prepare","session_id":null,"outcome":"completed","exit_code":0,"usage":{"input_tokens":null,"output_tokens":null,"cached_input_tokens":null,"cost_usd":null},"skills":null,"recorded_at":"2026-11-19T06:10:03Z"}"#,
            r#"{"type":"step_result","step":"prepare","session_id":null,"outcome":"completed","exit_code":0,"usage":{"input_tokens":null,"output_tokens":null,"cached_input_tokens":null,"cost_usd":null},"skills":null,"refused_beyond_limit":0,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        ),
    ];
    for (name, old, written) in rows {
        let recorded: RecordedQuestEvent =
            serde_json::from_str(old).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            serde_json::to_string(&recorded).expect("an event serializes"),
            written,
            "{name}"
        );
    }
}

/// Every kind of event a quest keeps reads back from its line with the time the quest kept it,
/// the time last; a kept line needs a time and is never `version`, and the `version` line of
/// `quest logs --json` has no time. The published `quest-logs-event` schema says the same.
#[test]
fn a_recorded_quest_event_reads_back() {
    let kept = [
        r#"{"type":"quest","name":"change","id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","attempt":1,"workspace":"/home/me/app","recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"step","step":"tests","check_of":"implement","member":null,"run":"cargo test\n","turn":1,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"session","step":"implement","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","name":"pr-12","agent":"ghcr.io/acme/reviewer","package_digest":"sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67","harness":"claude-code","workspace":"/home/me/app","backend":"host","network":null,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"progress","step":null,"phase":"fetching","recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"warning","step":"code","code":"permission_denied","message":"w","details":null,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"activity","step":"tests","update":"output","text":"   Compiling pandra","tool_call_id":null,"title":null,"kind":null,"status":null,"entries":null,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"answer","step":"triage","text":null,"data":{"size":"small"},"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"error","step":null,"code":"quest_checks_failed","origin":"pandra","message":"m","issues":[],"details":null,"remediation":[],"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"step_result","step":"implement","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","outcome":"completed","exit_code":0,"usage":{"input_tokens":null,"output_tokens":null,"cached_input_tokens":null,"cost_usd":null},"skills":null,"refused_beyond_limit":0,"recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"next","step":"triage","to":"end","recorded_at":"2026-11-19T06:10:03Z"}"#,
        r#"{"type":"result","quest_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","outcome":"failed","exit_code":1,"usage":{"input_tokens":18432,"output_tokens":912,"cached_input_tokens":15360,"cost_usd":0.0421},"recorded_at":"2026-11-19T06:10:03Z"}"#,
    ];
    let time: Timestamp = "2026-11-19T06:10:03Z".parse().expect("a time");
    for line in kept {
        let recorded: RecordedQuestEvent =
            serde_json::from_str(line).unwrap_or_else(|error| panic!("{line} reads back: {error}"));
        assert_eq!(recorded.recorded_at, time, "{line}");
        let written = serde_json::to_string(&recorded).expect("an event serializes");
        assert_eq!(written, line);
        let as_logged =
            serde_json::to_string(&QuestLogLine::Recorded(recorded)).expect("a line serializes");
        assert_eq!(as_logged, line);
    }
    let version = QuestLogLine::Version(QuestLogVersion::Version {
        schema_version: "1.0".to_owned(),
    });
    let version_line = r#"{"type":"version","schema_version":"1.0"}"#;
    assert_eq!(
        serde_json::to_string(&version).expect("a line serializes"),
        version_line
    );
    let refused = [
        r#"{"type":"step_result","step":"implement","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","outcome":"completed","exit_code":0,"usage":{"input_tokens":null,"output_tokens":null,"cached_input_tokens":null,"cost_usd":null}}"#,
        r#"{"type":"version","schema_version":"1.0","recorded_at":"2026-11-19T06:10:03Z"}"#,
    ];
    for line in refused {
        assert!(
            serde_json::from_str::<RecordedQuestEvent>(line).is_err(),
            "{line} is no kept event"
        );
    }

    let schemas = pandra_protocol::schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(name, _)| *name == "quest-logs-event.schema.json")
        .expect("quest-logs-event is a published schema");
    let validator = jsonschema::validator_for(schema).expect("the schema compiles");
    let valid = |line: &str| {
        let instance: Value = serde_json::from_str(line).expect("a line is JSON");
        validator.is_valid(&instance)
    };
    for line in kept.into_iter().chain([version_line]) {
        assert!(valid(line), "the schema accepts {line}");
    }
    for line in refused {
        assert!(!valid(line), "the schema refuses {line}");
    }
}
