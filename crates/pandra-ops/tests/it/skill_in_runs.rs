//! Pandra's own skill in a run's harness home: added below the maximum nesting depth, left out at
//! it and when the package has a skill of that name, and part of the environment's identity;
//! the plugin folders of a package's namespaces beside it; and a `read-only` resume refused by a
//! subagent or skill left beside them.

use std::fs;
use std::path::Path;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, resume_in};
use pandra_ops::{Context, RunRequest, SKILL_FILES, SKILL_MD, dry_run_resume};
use pandra_protocol::{ErrorCode, InteractionMode, IssueCode, Outcome, RunId, SessionId};
use pandra_state::{SessionRecord, Sessions, home_dir};
use serde_json::json;

use crate::common::runs::{RunFixture, request};
use crate::common::{load_trusted, write_package};
/// The package's own skill named `pandra`, which Pandra must not replace.
const OWN_SKILL: &str = "---\nname: pandra\ndescription: The package's own.\n---\nMine.\n";

/// Runs `request` in `cx` and returns the session, which must have completed.
async fn completed(f: &RunFixture, cx: &Context, request: RunRequest) -> SessionRecord {
    let outcome = f.run_in(cx, request).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let id: SessionId = outcome.result.session_id.expect("a session");
    Sessions::open(cx.dirs())
        .expect("open the sessions")
        .read(&id)
        .expect("a readable record")
        .expect("a record")
}

/// The `SKILL.md` the harness finds for skill `pandra` in the session's home, if any.
fn home_skill(f: &RunFixture, session: &SessionRecord) -> Option<String> {
    let path = home_dir(&f.data_dir(), &session.id).join("skills/pandra/SKILL.md");
    fs::read_to_string(path).ok()
}

/// A run of the loaded agent `ns`.
fn ns_request() -> RunRequest {
    RunRequest {
        reference: "ns".to_owned(),
        ..request()
    }
}

/// Whether the run `run` recorded that it got Pandra's skill.
fn recorded(cx: &Context, run: &RunId) -> bool {
    Sessions::open(cx.dirs())
        .expect("open the sessions")
        .read_run(run)
        .expect("a readable run record")
        .expect("a run record")
        .pandra_skill
}

#[tokio::test]
async fn the_skill_is_added_at_every_depth() {
    let f = RunFixture::new().await;
    let top_cx = f.context(&[]);

    // Depth 0 of the default maximum 1.
    let top = completed(&f, &top_cx, request()).await;
    // Every file, so that the references `SKILL.md` names are there to read.
    let skill = home_dir(&f.data_dir(), &top.id).join("skills/pandra");
    for (path, contents) in SKILL_FILES {
        let found = fs::read_to_string(skill.join(path)).ok();
        assert_eq!(found.as_deref(), Some(contents), "depth 0: {path}");
    }
    assert!(recorded(&top_cx, &top.runs[0].run_id), "depth 0");

    // Depth 1 of 1, a run its agent started: it cannot start runs of its own, and the skill also
    // tells it which agent it is.
    let parent_run = top.runs[0].run_id.to_string();
    let nested_cx = f.context(&[("PANDRA_RUN_ID", parent_run)]);
    let nested = completed(&f, &nested_cx, request()).await;
    assert_eq!(
        home_skill(&f, &nested).as_deref(),
        Some(SKILL_MD),
        "depth 1"
    );
    assert!(recorded(&nested_cx, &nested.runs[0].run_id), "depth 1");
}

#[tokio::test]
async fn a_resume_records_the_skill_too() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let created = completed(&f, &cx, request()).await;

    let resumed = resume_in(
        &cx,
        ResumeRequest {
            session: SessionChoice::Named(created.id.to_string()),
            prompt: ResumePrompt::Text("Again.".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(resumed.result.outcome, Outcome::Completed, "{}", f.events());
    let record = Sessions::open(cx.dirs())
        .expect("open the sessions")
        .read(&created.id)
        .expect("a readable record")
        .expect("a record");
    let [_, second] = record.runs.as_slice() else {
        panic!("two runs: {:?}", record.runs);
    };
    assert!(recorded(&cx, &second.run_id));
}

#[tokio::test]
async fn a_package_skill_named_pandra_is_kept() {
    let f = RunFixture::new().await;
    let project = f.project();
    fs::create_dir_all(project.join("skills/pandra")).expect("create the skill directory");
    fs::write(project.join("skills/pandra/SKILL.md"), OWN_SKILL).expect("write the skill");
    let definition = project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str("\n[skills.pandra]\npath = \"skills/pandra\"\n");
    fs::write(&definition, text).expect("write pandra.toml");
    let cx = f.context(&[]);

    let session = completed(&f, &cx, request()).await;

    assert_eq!(home_skill(&f, &session).as_deref(), Some(OWN_SKILL));
    assert!(!recorded(&cx, &session.runs[0].run_id));
}

#[tokio::test]
async fn a_run_past_the_maximum_depth_suggests_no_rerun() {
    let f = RunFixture::new().await;
    let top = completed(&f, &f.context(&[]), request()).await;
    let child_cx = f.context(&[("PANDRA_RUN_ID", top.runs[0].run_id.to_string())]);
    let child = completed(&f, &child_cx, request()).await;

    let grandchild_cx = f.context(&[("PANDRA_RUN_ID", child.runs[0].run_id.to_string())]);
    let outcome = f.run_in(&grandchild_cx, request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.last_error();
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::NestingDepthExceeded]);
    // The same command would fail again from where it ran.
    assert_eq!(error.remediation, Vec::new());
}

#[tokio::test]
async fn a_namespaced_skill_named_pandra_is_kept() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("ns.agent.tar");
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"tools": ["pandra"]},
            "skills": ["pandra"],
        }),
        &[("skills/pandra/SKILL.md", OWN_SKILL)],
    );
    load_trusted(&cx, &file, "ns").await;

    let session = completed(&f, &cx, ns_request()).await;

    assert!(!recorded(&cx, &session.runs[0].run_id));
    let home = home_dir(&f.data_dir(), &session.id);
    assert_eq!(
        fs::read_to_string(home.join("skills/plugin_tools/skills/pandra/SKILL.md"))
            .expect("the package's skill"),
        OWN_SKILL
    );
    assert!(
        fs::symlink_metadata(home.join("skills/pandra")).is_err(),
        "a second pandra in the home"
    );
    let folder = fs::read_link(home.join("skills/plugin_tools")).expect("a link");
    let generation = folder
        .parent()
        .and_then(Path::parent)
        .expect("the generation");
    assert!(
        !generation.join("skills/pandra").exists(),
        "a second pandra in the generation"
    );
}

#[tokio::test]
async fn pandras_skill_sits_beside_plugin_folders() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("ns.agent.tar");
    let brainstorming = "---\nname: brainstorming\ndescription: d\n---\n";
    let review = "---\nname: review\ndescription: d\n---\n";
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"superpowers": ["brainstorming"]},
            "skills": ["brainstorming", "review"],
        }),
        &[
            ("skills/brainstorming/SKILL.md", brainstorming),
            ("skills/review/SKILL.md", review),
        ],
    );
    load_trusted(&cx, &file, "ns").await;

    let session = completed(&f, &cx, ns_request()).await;

    assert!(recorded(&cx, &session.runs[0].run_id));
    let home = home_dir(&f.data_dir(), &session.id);
    let mut names: Vec<String> = fs::read_dir(home.join("skills"))
        .expect("the home's skills")
        .map(|entry| {
            let entry = entry.expect("an entry");
            assert!(
                entry.file_type().expect("a type").is_symlink(),
                "{:?} is not a link",
                entry.path()
            );
            entry.file_name().into_string().expect("a UTF-8 name")
        })
        .collect();
    names.sort();
    assert_eq!(names, ["pandra", "plugin_superpowers", "review"]);
    assert!(
        fs::read_link(home.join("skills/plugin_superpowers"))
            .expect("a link")
            .ends_with("plugins/superpowers")
    );
    let read = |path: &str| fs::read_to_string(home.join(path)).expect(path);
    assert_eq!(read("skills/pandra/SKILL.md"), SKILL_MD);
    assert_eq!(
        read("skills/plugin_superpowers/skills/brainstorming/SKILL.md"),
        brainstorming
    );
    assert_eq!(read("skills/review/SKILL.md"), review);
}

#[tokio::test]
async fn a_skill_that_cannot_be_prepared_is_named_under_its_namespace() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("ns.agent.tar");
    // Hooks in a flow mapping, which preparation refuses to edit.
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"tools": ["b"]},
            "skills": ["b"],
        }),
        &[(
            "skills/b/SKILL.md",
            "---\n{name: b, description: d, hooks: {}}\n---\n",
        )],
    );
    load_trusted(&cx, &file, "ns").await;

    let outcome = f.run_in(&cx, ns_request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed, "{}", f.events());
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::PackageInvalid);
    assert!(
        error
            .message
            .starts_with("skill tools:b cannot be prepared for the harness: "),
        "{}",
        error.message
    );
}

/// A subagent or a skill the agent or the user left in the home of a Claude Code session refuses
/// a `read-only` resume, and the plan of one shows the problem; the skill Pandra generated there,
/// and the skills Claude Code synchronizes from the account, do not.
#[tokio::test]
async fn a_subagent_or_skill_in_the_home_refuses_read_only() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let created = completed(&f, &cx, request()).await;
    let home = home_dir(&f.data_dir(), &created.id);
    assert!(home.join("skills/pandra").exists(), "a generated skill");
    let write = |path: &str, text: &str| {
        let path = home.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
        fs::write(&path, text).expect("write the file");
        path
    };
    write("skills/synced/pdf/SKILL.md", "---\nname: pdf\n---\nRead.\n");
    let agent = write(
        "agents/writer.md",
        "---\nname: writer\npermissionMode: acceptEdits\n---\nWrite.\n",
    );
    f.configure("[defaults]\npermission-mode = \"read-only\"\n");
    let resume = || ResumeRequest {
        session: SessionChoice::Named(created.id.to_string()),
        prompt: ResumePrompt::Text("Again.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    };
    let refusal = |path: &Path| {
        format!(
            "{} would let the harness act beyond read-only; remove it, or run in auto",
            path.display()
        )
    };

    let planned = dry_run_resume(&cx, resume()).await.expect("a plan");
    let refused = resume_in(&cx, resume(), f.temp.path()).await;

    let problems: Vec<_> = planned
        .problems
        .iter()
        .map(|problem| (problem.issue.code, problem.issue.message.clone()))
        .collect();
    assert_eq!(
        problems,
        [(IssueCode::PermissionModeUnavailable, refusal(&agent))]
    );
    assert_eq!(
        planned.problems[0].issue.details,
        Some(serde_json::json!({"permission_mode": "read-only"}))
    );
    assert_eq!(refused.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message),
        (ErrorCode::PermissionModeUnavailable, refusal(&agent))
    );

    fs::remove_file(&agent).expect("remove the subagent");
    let mine = write("skills/mine/SKILL.md", "---\nname: mine\n---\nWrite.\n");
    let refused = resume_in(&cx, resume(), f.temp.path()).await;
    assert_eq!(refused.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message),
        (
            ErrorCode::PermissionModeUnavailable,
            refusal(mine.parent().expect("skills/mine"))
        )
    );

    fs::remove_dir_all(mine.parent().expect("skills/mine")).expect("remove the skill");
    let resumed = resume_in(&cx, resume(), f.temp.path()).await;
    assert_eq!(resumed.result.outcome, Outcome::Completed, "{}", f.events());
}
