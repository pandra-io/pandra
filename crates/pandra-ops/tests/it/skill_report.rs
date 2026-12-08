//! The skills a run loaded: the lists its end reads from the harness's record of each session's
//! conversation, as the `result` event and the run record give them.

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{ContextOptions, OperationLimits, RunOptions, RunOutcome};
use pandra_protocol::{
    AddedSource, ErrorCode, InteractionMode, Outcome, PermissionMode, RunSkills, SessionId,
};
use pandra_test_support::{Scenario, Step};
use serde_json::json;

use crate::common::runs::{RunFixture, request};
use crate::common::sessions::{START, TestClock};
use crate::common::write;

/// Where the fake Claude Code records the conversation of the session it runs.
const CLAUDE_RECORD: &str =
    "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl";

/// RFC 3339 for `seconds` after [`START`], as Claude Code records a line's time.
fn at(seconds: i64) -> String {
    let time = START.checked_add_signed(seconds).expect("after the epoch");
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time);
    let whole = pandra_protocol::Timestamp::from_system_time(time).to_string();
    format!("{}.000Z", whole.trim_end_matches('Z'))
}

/// A Claude Code record line of a Skill call that loads `skill`, recorded at `time`.
fn skill_call(time: &str, skill: &str) -> String {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "timestamp": time,
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": format!("toolu_{skill}"), "name": "Skill", "input": {"skill": skill}}
        ]},
    })
    .to_string()
}

/// A Claude Code run that appends `lines` to its record of the conversation, then answers.
fn loading(lines: &[String]) -> Scenario {
    let mut scenario = Scenario::answer("Done.");
    let appends = lines.iter().map(|line| Step::AppendFile {
        path: CLAUDE_RECORD.to_owned(),
        text: line.clone(),
    });
    scenario.steps.splice(0..0, appends);
    scenario
}

/// A project whose package has the skills `lint`, `review`, and `simplify`, on a clock that
/// stands at [`START`] until a test moves it.
async fn fixture() -> (RunFixture, Arc<TestClock>) {
    let clock = Arc::new(TestClock(START.into()));
    let f = RunFixture::builder()
        .clock(Arc::<TestClock>::clone(&clock))
        .build()
        .await;
    with_skills(&f);
    (f, clock)
}

/// Gives the package of `f` the skills `lint`, `review`, and `simplify`.
fn with_skills(f: &RunFixture) {
    let mut definition = String::new();
    for name in ["lint", "review", "simplify"] {
        writeln!(definition, "\n[skills.{name}]\npath = \"skills/{name}\"")
            .expect("a string takes the text");
        let text = format!("---\nname: {name}\ndescription: d\n---\nBody.\n");
        write(
            &f.project(),
            &[(&format!("skills/{name}/SKILL.md"), text.as_bytes())],
        );
    }
    f.define(&definition);
}

/// The lists of `outcome`'s `result` event.
fn skills(f: &RunFixture, outcome: &RunOutcome) -> Option<RunSkills> {
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    outcome.result.skills.clone()
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// A resume of `session` with a prompt.
fn resume(session: &SessionId) -> ResumeRequest {
    ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("Again.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: RunOptions::default(),
    }
}

#[tokio::test]
async fn a_resumed_run_counts_the_conversations_loads() {
    let (f, clock) = fixture().await;
    f.play(&loading(&[skill_call(&at(10), "review")]));
    let first = f.run(request()).await;
    let session = first.result.session_id.expect("a session");
    clock.set(START + 60);
    f.play(&loading(&[skill_call(&at(70), "simplify")]));

    let second = f.resume(resume(&session)).await;

    assert_eq!(
        skills(&f, &second),
        Some(RunSkills {
            loaded: names(&["review", "simplify"]),
            preloaded: Vec::new(),
            not_loaded: names(&["lint", "pandra"]),
            loaded_in_run: names(&["simplify"]),
        })
    );
}

/// A load the record times before the run's own message, as after the clock went back, is still
/// the run's: an entry never belongs to an earlier run than the one before it.
#[tokio::test]
async fn a_load_after_the_run_s_message_is_the_run_s_when_the_clock_went_back() {
    let (f, clock) = fixture().await;
    f.play(&loading(&[]));
    let first = f.run(request()).await;
    let session = first.result.session_id.expect("a session");
    clock.set(START + 60);
    let message = json!({
        "type": "user",
        "isSidechain": false,
        "timestamp": at(70),
        "message": {"role": "user", "content": "Again."},
    })
    .to_string();
    f.play(&loading(&[message, skill_call(&at(30), "simplify")]));

    let second = f.resume(resume(&session)).await;

    let lists = skills(&f, &second).expect("the lists");
    assert_eq!(
        (lists.loaded, lists.loaded_in_run),
        (names(&["simplify"]), names(&["simplify"]))
    );
}

/// A row of `a_run_counts_each_skill_once_from_the_whole_record`: its name, the record lines the
/// run writes, and the run's `loaded` and `loaded_in_run`.
type LoadRow = (
    &'static str,
    Vec<String>,
    &'static [&'static str],
    &'static [&'static str],
);

/// What one run loads, by the record lines it writes.
#[tokio::test]
async fn a_run_counts_each_skill_once_from_the_whole_record() {
    let rows: [LoadRow; 3] = [
        (
            "a load recorded before the first run, as a fork copies it",
            vec![skill_call(&at(-100), "review")],
            &["review"],
            &[],
        ),
        (
            "a skill loaded twice",
            vec![skill_call(&at(10), "review"), skill_call(&at(20), "review")],
            &["review"],
            &["review"],
        ),
        (
            "names that are no skill's",
            vec![
                skill_call(&at(10), "a b"),
                skill_call(&at(11), "ns:"),
                skill_call(&at(12), "re\u{7}view"),
                skill_call(&at(13), "superpowers:brainstorming"),
            ],
            &["superpowers:brainstorming"],
            &["superpowers:brainstorming"],
        ),
    ];
    for (name, lines, loaded, in_run) in rows {
        let (f, _clock) = fixture().await;
        f.play(&loading(&lines));
        let lists = skills(&f, &f.run(request()).await).expect(name);
        assert_eq!(
            (lists.loaded, lists.loaded_in_run),
            (names(loaded), names(in_run)),
            "{name}"
        );
    }
}

#[tokio::test]
async fn other_skills_stop_at_the_cap() {
    let (f, _clock) = fixture().await;
    let mut lines: Vec<String> = (0..101)
        .map(|i| skill_call(&at(10), &format!("other-{i:03}")))
        .collect();
    lines.push(skill_call(&at(11), "review"));
    f.play(&loading(&lines));

    let lists = skills(&f, &f.run(request()).await).expect("the lists");

    assert_eq!(lists.loaded.len(), 101);
    assert_eq!(lists.loaded[0], "other-000");
    assert_eq!(lists.loaded[99], "other-099");
    assert_eq!(lists.loaded[100], "review");
}

#[tokio::test]
async fn not_loaded_leaves_out_the_loaded_and_the_preloaded() {
    let (f, _clock) = fixture().await;
    f.configure(&format!(
        "[agents.\"{}\"]\npreload-skills = [\"simplify\"]\n",
        f.identity()
    ));
    f.play(&loading(&[skill_call(&at(10), "review")]));

    let lists = skills(&f, &f.run(request()).await);

    assert_eq!(
        lists,
        Some(RunSkills {
            loaded: names(&["review"]),
            preloaded: names(&["simplify"]),
            not_loaded: names(&["lint", "pandra"]),
            loaded_in_run: names(&["review"]),
        })
    );
}

#[tokio::test]
async fn a_missing_record_gives_unknown_lists() {
    let (f, _clock) = fixture().await;
    f.play(&Scenario::answer("Done."));

    let outcome = f.run(request()).await;

    assert_eq!(skills(&f, &outcome), None);
    let session = outcome.result.session_id.expect("a session");
    let record = f.record(&session);
    let run = f
        .sessions()
        .read_run(&record.runs[0].run_id)
        .expect("readable")
        .expect("the run");
    assert_eq!(run.skills, Vec::new());
}

/// A fixture of `program` playing `scenario`, which first writes an empty record of the
/// conversation at `record`, with `~/.agents/skills/notes`.
async fn with_user_skill(program: &str, scenario: Scenario, record: &str) -> RunFixture {
    let mut scenario = scenario;
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: record.to_owned(),
            contents: String::new(),
        },
    );
    let f = RunFixture::builder()
        .program(program)
        .scenario(&scenario)
        .build()
        .await;
    write(
        &f.temp.path().join("home/.agents/skills/notes"),
        &[("SKILL.md", b"---\nname: notes\ndescription: d\n---\n")],
    );
    f
}

/// A request in the permission mode `permission`, which the fake harness runs in, with the skill
/// sources `sources`.
fn with_sources(
    permission: Option<PermissionMode>,
    sources: Vec<AddedSource>,
) -> pandra_ops::RunRequest {
    pandra_ops::RunRequest {
        options: RunOptions {
            permission,
            skill_sources: Some(sources),
            ..RunOptions::default()
        },
        ..request()
    }
}

#[tokio::test]
async fn the_users_skills_count_in_not_loaded() {
    let codex_record = "${env:CODEX_HOME}/sessions/rollout-c0de.jsonl";
    let rows = [
        (
            "Codex with home",
            "codex",
            Scenario::codex_headless("Done."),
            codex_record,
            Some(PermissionMode::Auto),
            vec![AddedSource::Pandra, AddedSource::Home],
            true,
        ),
        (
            "Pi with home",
            "pi",
            Scenario::pi_answer("Done."),
            "${arg:--session}",
            Some(PermissionMode::Bypass),
            vec![AddedSource::Pandra, AddedSource::Home],
            true,
        ),
        (
            "Codex without home",
            "codex",
            Scenario::codex_headless("Done."),
            codex_record,
            Some(PermissionMode::Auto),
            vec![AddedSource::Pandra],
            false,
        ),
    ];
    for (name, program, scenario, record, permission, sources, counted) in rows {
        let f = with_user_skill(program, scenario, record).await;
        let outcome = f.run(with_sources(permission, sources)).await;
        let lists = skills(&f, &outcome).expect(name);
        assert_eq!(
            lists.not_loaded.contains(&"notes".to_owned()),
            counted,
            "{name}: {lists:?}"
        );
    }
}

#[tokio::test]
async fn the_users_skills_past_the_walks_bound_are_not_counted() {
    let f = with_user_skill(
        "codex",
        Scenario::codex_headless("Done."),
        "${env:CODEX_HOME}/sessions/rollout-c0de.jsonl",
    )
    .await;
    // One skill more than the walk takes.
    let skills_dir = f.temp.path().join("home/.agents/skills");
    for i in 0..1000 {
        let dir = skills_dir.join(format!("extra-{i:04}"));
        fs::create_dir_all(&dir).expect("create the skill");
        fs::write(dir.join("SKILL.md"), "x").expect("write the skill");
    }

    let outcome = f
        .run(with_sources(
            Some(PermissionMode::Auto),
            vec![AddedSource::Pandra, AddedSource::Home],
        ))
        .await;

    let lists = skills(&f, &outcome).expect("the lists");
    assert_eq!(lists.not_loaded, names(&["pandra"]));
}

#[tokio::test]
async fn a_resume_that_never_starts_has_no_lists() {
    let codex_record = "${env:CODEX_HOME}/sessions/rollout-c0de.jsonl";
    let f = with_user_skill("codex", Scenario::codex_headless("Done."), codex_record).await;
    let first = f
        .run(with_sources(
            Some(PermissionMode::Auto),
            vec![AddedSource::Pandra],
        ))
        .await;
    let session = first.result.session_id.expect("a session");
    assert!(first.result.skills.is_some(), "{}", f.events());
    // More skills in the workspace than the launch's walk of Codex's skill directories takes, so
    // the resume fails before Codex starts.
    let skills_dir = PathBuf::from(&f.record(&session).workspace.path).join(".agents/skills");
    for i in 0..=1000 {
        let dir = skills_dir.join(format!("extra-{i:04}"));
        fs::create_dir_all(&dir).expect("create the skill");
        fs::write(dir.join("SKILL.md"), "x").expect("write the skill");
    }
    f.play(&Scenario::codex_resumed("Again."));

    let resumed = f.resume(resume(&session)).await;

    assert_eq!(
        f.last_error().code,
        ErrorCode::WorkspaceSkillsTooMany,
        "{}",
        f.events()
    );
    assert_eq!(resumed.result.skills, None);
    let record = f.record(&session);
    let run = f
        .sessions()
        .read_run(&record.runs[1].run_id)
        .expect("readable")
        .expect("the run");
    assert_eq!(run.skills, Vec::new());
}

#[tokio::test]
async fn a_headless_run_reports_its_skills_in_the_result_and_the_record() {
    let (f, _clock) = fixture().await;
    f.play(&loading(&[skill_call(&at(10), "review")]));

    let outcome = f.run(request()).await;

    let lists = skills(&f, &outcome).expect("the lists");
    assert_eq!(lists.loaded, names(&["review"]));
    let session = outcome.result.session_id.expect("a session");
    let record = f.record(&session);
    let run = f
        .sessions()
        .read_run(&record.runs[0].run_id)
        .expect("readable")
        .expect("the run");
    assert_eq!(run.skills_of(&session), Some(&lists));
}

/// A record that ends exactly at what is left of the budget is read whole; one a byte longer is
/// not read, so its lists are unknown.
#[tokio::test]
async fn a_record_that_fills_the_budget_gives_its_lists() {
    let lines = [skill_call(&at(10), "review")];
    let length = lines.iter().map(|line| line.len() + 1).sum::<usize>();
    let rows = [
        ("exactly the record", length, Some(names(&["review"]))),
        ("a byte short of it", length - 1, None),
    ];
    for (name, budget, loaded) in rows {
        let clock = Arc::new(TestClock(START.into()));
        let f = RunFixture::builder()
            .clock(clock)
            .options(ContextOptions {
                limits: OperationLimits {
                    skill_report_bytes: budget,
                    ..OperationLimits::default()
                },
                ..ContextOptions::default()
            })
            .build()
            .await;
        with_skills(&f);
        f.play(&loading(&lines));
        let lists = skills(&f, &f.run(request()).await);
        assert_eq!(lists.map(|lists| lists.loaded), loaded, "{name}");
    }
}

/// A resume charges the first run's record to the budget before it reads the conversation's
/// record, which would fit alone. Each row resumes a session of its own with one earlier run, so
/// the short row is short by one byte.
#[tokio::test]
async fn the_earlier_runs_records_share_the_budget() {
    let rows: [(&str, usize, Option<Vec<String>>); 2] = [
        ("both fit", 0, Some(names(&["review"]))),
        ("a byte short of both", 1, None),
    ];
    for (name, short, loaded) in rows {
        let (f, clock) = fixture().await;
        f.play(&loading(&[skill_call(&at(10), "review")]));
        let first = f.run(request()).await;
        let session = first.result.session_id.expect("a session");
        let record = f.record(&session);
        let conversation = record.conversation.as_ref().and_then(|c| c.path.clone());
        let conversation = fs::metadata(conversation.expect("a recorded conversation"))
            .expect("the conversation's record")
            .len();
        let earlier = fs::metadata(
            f.data_dir()
                .join("run")
                .join(format!("{}.json", record.runs[0].run_id)),
        )
        .expect("the first run's record")
        .len();
        let both = usize::try_from(conversation + earlier).expect("small");
        clock.set(START + 60);
        f.play(&Scenario::answer("Done."));
        let cx = f.context_with(
            ContextOptions {
                limits: OperationLimits {
                    skill_report_bytes: both - short,
                    ..OperationLimits::default()
                },
                ..f.options()
            },
            &[],
        );

        let resumed = f.resume_in(&cx, resume(&session)).await;

        assert_eq!(
            skills(&f, &resumed).map(|lists| lists.loaded),
            loaded,
            "{name}"
        );
    }
}

/// The lists are kept while they fit `skill_lists_bytes`, counted as each name's bytes and 32 more,
/// and 256 for the object: a run that loads `review` takes 446 bytes for `review` twice, `lint`,
/// `pandra`, and `simplify`.
#[tokio::test]
async fn lists_are_kept_up_to_their_bytes_as_counted() {
    let rows = [
        ("exactly the lists", 446, Some(names(&["review"]))),
        ("a byte short of them", 445, None),
    ];
    for (name, bytes, loaded) in rows {
        let clock = Arc::new(TestClock(START.into()));
        let f = RunFixture::builder()
            .clock(clock)
            .options(ContextOptions {
                limits: OperationLimits {
                    skill_lists_bytes: bytes,
                    ..OperationLimits::default()
                },
                ..ContextOptions::default()
            })
            .build()
            .await;
        with_skills(&f);
        f.play(&loading(&[skill_call(&at(10), "review")]));

        let lists = skills(&f, &f.run(request()).await);

        assert_eq!(lists.map(|lists| lists.loaded), loaded, "{name}");
    }
}

/// Lists the run record has no room for are unknown in the `result` event too, as `session
/// inspect` and `session wait` read them from the record.
#[tokio::test]
async fn lists_the_record_cannot_keep_are_unknown_in_the_result() {
    let clock = Arc::new(TestClock(START.into()));
    let f = RunFixture::builder()
        .clock(clock)
        .options(ContextOptions {
            limits: OperationLimits {
                skill_lists_bytes: 1,
                ..OperationLimits::default()
            },
            ..ContextOptions::default()
        })
        .build()
        .await;
    with_skills(&f);
    f.play(&loading(&[skill_call(&at(10), "review")]));

    let outcome = f.run(request()).await;

    assert_eq!(skills(&f, &outcome), None);
    let session = outcome.result.session_id.expect("a session");
    let run = f
        .sessions()
        .read_run(&f.record(&session).runs[0].run_id)
        .expect("readable")
        .expect("the run");
    assert_eq!(run.skills, Vec::new());
}

/// A plugin's skills are installed under its namespace, so each is listed once, by the name with
/// its namespace, never also by its bare name.
#[tokio::test]
async fn a_plugin_s_skills_are_listed_by_their_namespaced_names() {
    let clock = Arc::new(TestClock(START.into()));
    let f = RunFixture::builder().clock(clock).build().await;
    let skill = |name: &str| format!("---\nname: {name}\ndescription: d\n---\nBody.\n");
    write(
        &f.project(),
        &[
            ("plugin/.claude-plugin/plugin.json", br#"{"name":"tools"}"#),
            ("plugin/skills/greet/SKILL.md", skill("greet").as_bytes()),
            ("plugin/skills/lint/SKILL.md", skill("lint").as_bytes()),
        ],
    );
    f.define("\n[plugins.tools]\npath = \"plugin\"\n");
    f.play(&loading(&[skill_call(&at(10), "tools:lint")]));

    let outcome = f.run(request()).await;

    assert_eq!(
        skills(&f, &outcome),
        Some(RunSkills {
            loaded: names(&["tools:lint"]),
            preloaded: Vec::new(),
            not_loaded: names(&["pandra", "tools:greet"]),
            loaded_in_run: names(&["tools:lint"]),
        })
    );
}
