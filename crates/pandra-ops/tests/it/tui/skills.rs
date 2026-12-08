//! The skills a TUI run loaded: one object for each conversation it switched through, of that
//! conversation's own record, within the run's budgets.

use std::fs;
use std::path::Path;

use pandra_ops::session::{InspectSessionsRequest, WaitRequest, session_inspect, session_wait};
use pandra_ops::{OperationLimits, PromptChoice, RemoveOnExit, run_tui_in};
use pandra_protocol::{Event, RunId, RunSkills, SessionId, TuiSource};
use pandra_state::SessionSkills;
use pandra_test_support::{Scenario, Step};
use serde_json::json;

use super::{Fixture, Hooks, drive, tui_request};

/// A Claude Code record line of a Skill call that loads `skill`, recorded after every run here
/// started, so it is placed under the run that wrote it.
fn skill_call(skill: &str) -> String {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "timestamp": "2999-01-01T00:00:00.000Z",
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": format!("toolu_{skill}"), "name": "Skill", "input": {"skill": skill}}
        ]},
    })
    .to_string()
}

/// A TUI whose launch conversation loads `skill`, then waits for the signal that stops it.
fn tui_loading(skill: &str) -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![
            Step::AppendFile {
                path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id}.jsonl"
                    .to_owned(),
                text: skill_call(skill),
            },
            Step::WaitSignal,
        ],
    }
}

/// The conversation a switch reports, by its native ID, or the launch conversation's.
enum Native {
    New(&'static str),
    Launch,
}

/// Runs a TUI of `f` that switches to each conversation of `switches`, with how it switched and
/// the skill its record loads, `None` for one it returns to, then stops the run. Returns the run
/// and the session of each conversation, the launch's first.
async fn switching(
    f: &Fixture,
    switches: &[(Native, TuiSource, Option<&str>)],
) -> (RunId, Vec<SessionId>) {
    let tui = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    );
    let script = async {
        let mut hooks = Hooks::connect(f, 0).await;
        let argv = &hooks.harness.argv;
        let at = argv.iter().position(|arg| arg == "--session-id");
        let launch_native = argv[at.expect("--session-id") + 1].clone();
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch = status.active_session.expect("the launch session");
        let home = f.home(f.record(&launch).home_id());
        let mut sessions = vec![launch];
        for (native, source, skill) in switches {
            let native = match native {
                Native::New(native) => (*native).to_owned(),
                Native::Launch => launch_native.clone(),
            };
            let transcript = skill.map(|skill| {
                let path = home.join(format!("{native}.jsonl"));
                fs::write(&path, format!("{}\n", skill_call(skill))).expect("write the record");
                path
            });
            let session = hooks
                .start(
                    &native,
                    *source,
                    transcript.as_deref().and_then(Path::to_str),
                )
                .await
                .expect("switched");
            sessions.push(session);
        }
        let run = hooks.run;
        hooks.stop().await;
        (run, sessions)
    };
    let (outcome, ended) = drive(Box::pin(tui), script).await;
    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    ended
}

/// The skills `loaded` of each of `sessions` that the record of `run` keeps, `None` for one it
/// keeps none for.
fn kept_loaded(f: &Fixture, run: &RunId, sessions: &[SessionId]) -> Vec<Option<Vec<String>>> {
    let record = f.run_record(run);
    sessions
        .iter()
        .map(|session| {
            record
                .skills_of(session)
                .map(|skills| skills.loaded.clone())
        })
        .collect()
}

/// The lists of the run's `result` event.
fn result_skills(f: &Fixture) -> Option<RunSkills> {
    f.events
        .events()
        .into_iter()
        .rev()
        .find_map(|event| match event {
            Event::Result(result) => Some(result.skills),
            _ => None,
        })
        .expect("a result")
}

/// A list of the one skill `name`.
fn one(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

#[tokio::test]
async fn a_switched_tui_run_keeps_each_sessions_lists() {
    let f = Fixture::with(&tui_loading("review")).await;

    let (run, sessions) = switching(
        &f,
        &[(Native::New("n2"), TuiSource::Clear, Some("simplify"))],
    )
    .await;

    assert_eq!(
        kept_loaded(&f, &run, &sessions),
        [Some(one("review")), Some(one("simplify"))]
    );
    for (session, loaded) in sessions.iter().zip(["review", "simplify"]) {
        let waited = session_wait(
            &f.cx,
            WaitRequest {
                session: session.to_string(),
                timeout: None,
            },
        )
        .await
        .expect("waited");
        assert_eq!(
            (waited.run_id, waited.skills.map(|skills| skills.loaded)),
            (run, Some(one(loaded))),
            "session wait {session}"
        );
        let inspected = session_inspect(
            &f.cx,
            InspectSessionsRequest {
                sessions: vec![session.to_string()],
                run: None,
            },
        )
        .await
        .expect("inspected");
        let shown = inspected.sessions[0]
            .runs
            .iter()
            .find(|detail| detail.run_id == run)
            .and_then(|detail| detail.skills.clone());
        assert_eq!(
            shown.map(|skills| skills.loaded),
            Some(one(loaded)),
            "session inspect {session}"
        );
    }
    assert_eq!(
        result_skills(&f).map(|skills| skills.loaded),
        Some(one("simplify")),
        "the conversation active at the end"
    );
}

/// The size of the record line [`skill_call`] writes for `skill`, with its line end.
fn record_bytes(skill: &str) -> usize {
    skill_call(skill).len() + 1
}

#[tokio::test]
async fn the_lists_stop_at_their_budgets() {
    // The conversations share one budget of records: the active one's fits, the earlier one's,
    // read after it, would pass what is left.
    let limits = OperationLimits {
        skill_report_bytes: record_bytes("lint") + record_bytes("a-much-longer-skill") - 1,
        ..OperationLimits::default()
    };
    let f = Fixture::with_limits("claude", &tui_loading("a-much-longer-skill"), limits).await;
    let (run, sessions) =
        switching(&f, &[(Native::New("n2"), TuiSource::Clear, Some("lint"))]).await;
    assert_eq!(
        kept_loaded(&f, &run, &sessions),
        [None, Some(one("lint"))],
        "one budget of records"
    );

    // A, B, A again, then C: the objects that fit are the active conversation's, C, then those of
    // the others in the reverse of the order the run first took them, B before A.
    let object = |name: &str| SessionSkills {
        session_id: sessions[0],
        skills: RunSkills {
            loaded: vec![name.to_owned()],
            preloaded: Vec::new(),
            not_loaded: vec!["pandra".to_owned()],
            loaded_in_run: vec![name.to_owned()],
        },
    };
    let limits = OperationLimits {
        skill_lists_bytes: object("skill-c").record_bytes() + object("skill-b").record_bytes(),
        ..OperationLimits::default()
    };
    let f = Fixture::with_limits("claude", &tui_loading("skill-a"), limits).await;
    let (run, sessions) = switching(
        &f,
        &[
            (Native::New("n2"), TuiSource::Clear, Some("skill-b")),
            (Native::Launch, TuiSource::Resume, None),
            (Native::New("n4"), TuiSource::Clear, Some("skill-c")),
        ],
    )
    .await;
    let (a, b, c) = (sessions[0], sessions[1], sessions[3]);
    assert_eq!(
        sessions[2], a,
        "the run returned to the launch conversation"
    );
    assert_eq!(
        kept_loaded(&f, &run, &[a, b, c]),
        [None, Some(one("skill-b")), Some(one("skill-c"))],
        "the active conversation first, then the others in reverse"
    );
}
