//! The Pandra-level instructions and skills in runs: which files are read, how a broken one stops
//! a run before anything starts, and which skills are left out with a warning.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{
    LoadRequest, RunRequest, SKILL_MD, TrustRequest, WorkspaceChoice, agent_load, agent_trust,
};
use pandra_package::Digest;
use pandra_protocol::{
    AddedRun, AddedSource, ErrorCode, InteractionMode, Issue, IssueCode, Outcome,
    RecordedInstructions, SessionId,
};
use pandra_state::{RunRecord, SessionRecord, Sessions, home_dir};
use pandra_test_support::{GitFixture, link_git};
use serde_json::json;

use crate::common::quests::quest_in_workspace;
use crate::common::runs::{RunFixture, request};
use crate::common::{write, write_package};

mod guide;
mod preload;
mod read_only;

/// Text that is not UTF-8, which fails a run that reads it as `AGENTS.md`.
const NOT_UTF8: &[u8] = b"Be brief.\n\xc3\x28\n";

/// The directory of the default configuration file, which holds the Pandra-level files.
fn pandra_dir(f: &RunFixture) -> PathBuf {
    f.temp.path().join("home/.config/pandra")
}

/// A configuration that adds the Pandra-level instructions and skills to every run.
const BOTH: &str = "[defaults]\ninstruction-sources = [\"pandra\"]\nskill-sources = [\"pandra\"]\n";

/// A configuration that adds every instruction source, in the spec's order, and the Pandra-level
/// skills.
const ALL: &str = "[defaults]\ninstruction-sources = [\"home\", \"pandra\", \"repo\"]\nskill-sources = [\"pandra\"]\n";

/// Claude Code's home in the contexts of [`claude_home`]: away from `~/.claude`, so that a read
/// of the default misses it.
fn claude_dir(f: &RunFixture) -> PathBuf {
    f.temp.path().join("claude-config")
}

/// The variables that make [`claude_dir`] Claude Code's home.
fn claude_home(f: &RunFixture) -> [(&'static str, String); 1] {
    [("CLAUDE_CONFIG_DIR", claude_dir(f).display().to_string())]
}

/// A repository `R` beside the project, with Git on `PATH`, which a run in a repository reads
/// it with.
fn repository(f: &RunFixture) -> PathBuf {
    let repo = f.temp.path().join("R");
    link_git(&f.bin());
    GitFixture::init(&repo);
    repo
}

/// A run of the project with `dir` as its workspace.
fn in_workspace(dir: &Path) -> RunRequest {
    RunRequest {
        workspace: WorkspaceChoice::Directory(dir.to_owned()),
        ..request()
    }
}

/// A fixture whose configuration file, at its default location, is [`BOTH`].
async fn configured() -> RunFixture {
    let f = RunFixture::new().await;
    f.configure(BOTH);
    f
}

/// A skill's `SKILL.md` naming it `name`.
fn skill_md(name: &str) -> Vec<u8> {
    format!("---\nname: {name}\ndescription: d\n---\nBody.\n").into_bytes()
}

/// Asserts the run in `f` with `cx`'s settings and `request` completed.
async fn assert_completes(f: &RunFixture, cx: &pandra_ops::Context, request: RunRequest) {
    let outcome = f.run_in(cx, request).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
}

/// Asserts the run of `request` failed with `configuration_invalid` naming `path`, before the
/// harness started (its version may be checked) and before a session was recorded.
async fn assert_fails_on(
    f: &RunFixture,
    cx: &pandra_ops::Context,
    request: RunRequest,
    path: &Path,
) {
    let outcome = f.run_in(cx, request).await;
    assert_eq!(outcome.result.outcome, Outcome::Failed, "{}", f.events());
    let error = f.last_error();
    assert_eq!(
        error.code,
        ErrorCode::ConfigurationInvalid,
        "{}",
        error.message
    );
    assert!(
        error.message.contains(&path.display().to_string()),
        "{}",
        error.message
    );
    assert!(
        f.harness()
            .invocations()
            .iter()
            .all(|invocation| invocation.argv[1..] == ["--version"]),
        "the harness started"
    );
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    assert!(
        sessions.list().expect("list").is_empty(),
        "a session was recorded"
    );
}

/// The skills the `pandra_skill_invalid` warnings name, in order.
fn left_out(warnings: &[Issue]) -> Vec<String> {
    warnings
        .iter()
        .filter(|issue| issue.code == IssueCode::PandraSkillInvalid)
        .map(|issue| {
            issue.details.as_ref().expect("details")["skill"]
                .as_str()
                .expect("a skill name")
                .to_owned()
        })
        .collect()
}

/// Without a source, by default or through the flags' `none` over [`ALL`], a run reads no file,
/// so broken ones do not stop it.
#[tokio::test]
async fn no_source_reads_nothing() {
    let rows: [(&str, &str, Option<Vec<AddedSource>>); 2] = [
        ("the default", "", None),
        ("the flags", ALL, Some(Vec::new())),
    ];
    for (case, config, flags) in rows {
        let f = RunFixture::new().await;
        f.configure(config);
        write(
            &pandra_dir(&f),
            &[("AGENTS.md", NOT_UTF8), ("skills", b"not a directory")],
        );
        write(&claude_dir(&f), &[("CLAUDE.md", NOT_UTF8)]);
        let repo = repository(&f);
        write(&repo, &[("CLAUDE.md", NOT_UTF8)]);
        let mut request = in_workspace(&repo);
        request.options.instruction_sources.clone_from(&flags);
        request.options.skill_sources = flags;
        let cx = f.context(&claude_home(&f));

        let outcome = f.run_in(&cx, request).await;

        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{case}: {}",
            f.events()
        );
        let session = outcome.result.session_id.expect("a session");
        assert_eq!(
            last_run(&cx, &session).added,
            AddedRun::default(),
            "{case}: the record holds the empty source lists"
        );
    }
}

/// A file of any source that is not UTF-8 fails the run before the harness starts: `home` and
/// `pandra` with the agent's files, `repo` once the workspace is known.
#[tokio::test]
async fn a_non_utf8_file_fails_the_run_before_anything_starts() {
    // (source, the file, relative to the fixture's directory)
    let rows = [
        ("pandra", "home/.config/pandra/AGENTS.md"),
        ("home", "claude-config/CLAUDE.md"),
        ("repo", "R/CLAUDE.md"),
    ];
    for (source, file) in rows {
        let f = RunFixture::new().await;
        f.configure(&format!(
            "[defaults]\ninstruction-sources = [\"{source}\"]\n"
        ));
        let repo = repository(&f);
        write(f.temp.path(), &[(file, NOT_UTF8)]);

        assert_fails_on(
            &f,
            &f.context(&claude_home(&f)),
            in_workspace(&repo),
            &f.temp.path().join(file),
        )
        .await;
    }
}

#[tokio::test]
async fn skills_that_are_not_a_directory_fail_the_run() {
    let f = configured().await;
    let path = pandra_dir(&f).join("skills");
    write(&pandra_dir(&f), &[("skills", b"not a directory")]);

    assert_fails_on(&f, &f.context(&[]), request(), &path).await;
}

#[tokio::test]
async fn the_files_beside_the_configuration_path_are_read() {
    // (case, AGENTS.md beside the link, AGENTS.md beside its target, fails)
    let cases: [(&str, &[u8], &[u8], bool); 2] = [
        ("a bad file beside the link", NOT_UTF8, b"Fine.\n", true),
        (
            "a bad file beside the target only",
            b"Fine.\n",
            NOT_UTF8,
            false,
        ),
    ];
    for (case, beside_link, beside_target, fails) in cases {
        let f = RunFixture::new().await;
        let dotfiles = f.temp.path().join("dotfiles");
        write(
            &dotfiles,
            &[
                ("config.toml", BOTH.as_bytes()),
                ("AGENTS.md", beside_target),
            ],
        );
        let dir = pandra_dir(&f);
        write(&dir, &[("AGENTS.md", beside_link)]);
        symlink(dotfiles.join("config.toml"), dir.join("config.toml")).expect("link the file");
        let cx = f.context(&[]);

        let outcome = f.run_in(&cx, request()).await;

        let expected = if fails {
            Outcome::Failed
        } else {
            Outcome::Completed
        };
        assert_eq!(outcome.result.outcome, expected, "{case}: {}", f.events());
        if fails {
            assert!(
                f.last_error().message.contains(&dir.display().to_string()),
                "{case}: {}",
                f.last_error().message
            );
        }
    }
}

#[tokio::test]
async fn no_config_and_missing_files_add_nothing() {
    // --no-config with broken files beside the default path.
    let f = configured().await;
    write(
        &pandra_dir(&f),
        &[("AGENTS.md", NOT_UTF8), ("skills", b"x")],
    );
    let cx = f.context_with(
        pandra_ops::ContextOptions {
            no_config: true,
            ..pandra_ops::ContextOptions::default()
        },
        &[],
    );
    assert_completes(&f, &cx, request()).await;

    // No files at all.
    let f = configured().await;
    let cx = f.context(&[]);
    assert_completes(&f, &cx, request()).await;
    assert!(f.warnings().is_empty(), "{:?}", f.warnings());
}

#[tokio::test]
async fn links_to_agents_md_and_skills_are_followed() {
    let f = configured().await;
    let elsewhere = f.temp.path().join("dotfiles");
    let dir = pandra_dir(&f);
    write(&elsewhere, &[("AGENTS.md", NOT_UTF8)]);
    symlink(elsewhere.join("AGENTS.md"), dir.join("AGENTS.md")).expect("link AGENTS.md");

    assert_fails_on(&f, &f.context(&[]), request(), &dir.join("AGENTS.md")).await;
    // The link was followed and the bytes read: a refused link would fail otherwise.
    let message = f.last_error().message;
    assert!(message.contains("is not UTF-8"), "{message}");

    // `skills/` as a link, and a skill directory in it as a link: both are read through, which
    // the warning for a SKILL.md naming another skill shows.
    let f = configured().await;
    let elsewhere = f.temp.path().join("dotfiles");
    let dir = pandra_dir(&f);
    write(
        &elsewhere,
        &[
            ("skills/renamed/SKILL.md", &skill_md("other")),
            ("linked/renamed/SKILL.md", &skill_md("other")),
        ],
    );
    symlink(elsewhere.join("skills"), dir.join("skills")).expect("link skills");
    assert_completes(&f, &f.context(&[]), request()).await;
    assert_read_through(&f.warnings());

    let f = configured().await;
    let elsewhere = f.temp.path().join("dotfiles");
    let dir = pandra_dir(&f);
    write(&elsewhere, &[("renamed/SKILL.md", &skill_md("other"))]);
    fs::create_dir_all(dir.join("skills")).expect("create skills");
    symlink(elsewhere.join("renamed"), dir.join("skills/renamed")).expect("link the skill");
    assert_completes(&f, &f.context(&[]), request()).await;
    assert_read_through(&f.warnings());
}

/// Asserts the one warning leaves out skill `renamed` for the name its SKILL.md gives, which
/// only reading the skill's files finds.
fn assert_read_through(warnings: &[Issue]) {
    assert_eq!(left_out(warnings), ["renamed"], "{warnings:?}");
    assert!(
        warnings[0].message.contains("names it"),
        "{}",
        warnings[0].message
    );
}

#[tokio::test]
async fn a_link_inside_a_skill_leaves_it_out() {
    let f = configured().await;
    let dir = pandra_dir(&f);
    write(
        &dir,
        &[
            ("skills/linked/SKILL.md", &skill_md("linked")),
            ("skills/plain/SKILL.md", &skill_md("plain")),
        ],
    );
    // A link to a file that exists, so following it would succeed.
    symlink(
        dir.join("skills/plain/SKILL.md"),
        dir.join("skills/linked/notes.md"),
    )
    .expect("link a file");

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let warnings = f.warnings();
    assert_eq!(left_out(&warnings), ["linked"]);
    let home = home_dir(
        &f.data_dir(),
        &outcome.result.session_id.expect("a session"),
    );
    assert!(
        home.join("skills/plain/SKILL.md").is_file(),
        "the other skill"
    );
    assert!(!home.join("skills/linked").exists(), "the left-out skill");
    assert!(
        warnings[0].message.contains("symbolic link"),
        "{}",
        warnings[0].message
    );
    let details = warnings[0].details.as_ref().expect("details");
    assert_eq!(
        details["path"],
        json!(dir.join("skills/linked").to_string_lossy())
    );
}

#[tokio::test]
async fn skills_that_cannot_be_used_are_left_out() {
    let f = configured().await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("ns.agent.tar");
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"superpowers": ["brainstorming"]},
            "skills": ["brainstorming"],
        }),
        &[(
            "skills/brainstorming/SKILL.md",
            "---\nname: brainstorming\ndescription: d\n---\n",
        )],
    );
    agent_load(
        &cx,
        LoadRequest {
            file,
            name: Some("ns".parse().expect("a local name")),
        },
    )
    .await
    .expect("load");
    agent_trust(
        &cx,
        TrustRequest {
            reference: "ns".to_owned(),
        },
    )
    .await
    .expect("trust");
    // (directory, SKILL.md's name): Pandra's own skill's name, a plugin skill's, and a name that
    // differs from the directory's.
    let cases = [
        ("pandra", "pandra"),
        ("brainstorming", "brainstorming"),
        ("mismatch", "other"),
    ];
    let files: Vec<(String, Vec<u8>)> = cases
        .iter()
        .map(|(dir, name)| (format!("skills/{dir}/SKILL.md"), skill_md(name)))
        .collect();
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, contents)| (path.as_str(), contents.as_slice()))
        .collect();
    write(&pandra_dir(&f), &files);

    let outcome = f
        .run_in(&cx, {
            let mut request = request();
            request.reference = "ns".to_owned();
            request.options.skill_sources = Some(vec![AddedSource::Pandra]);
            request
        })
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        left_out(&f.warnings()),
        ["brainstorming", "mismatch", "pandra"]
    );
    let session = outcome.result.session_id.expect("a session");
    let own = home_dir(&f.data_dir(), &session).join("skills/pandra/SKILL.md");
    assert_eq!(fs::read_to_string(own).expect("Pandra's skill"), SKILL_MD);
}

/// The text of the file the last conversation of the fake harness passes after `flag`.
fn passed(f: &RunFixture, flag: &str) -> String {
    let invocation = f
        .harness()
        .invocations()
        .into_iter()
        .rev()
        .find(|invocation| invocation.argv.iter().any(|arg| arg == flag))
        .unwrap_or_else(|| panic!("no conversation with {flag}"));
    let at = invocation
        .argv
        .iter()
        .position(|arg| arg == flag)
        .expect("the flag");
    fs::read_to_string(&invocation.argv[at + 1]).expect("the instructions")
}

/// The argument after each `flag` in the last launch's command line, in order.
fn arguments_after(f: &RunFixture, flag: &str) -> Vec<String> {
    let invocation = f.harness().invocations().pop().expect("a launch");
    invocation
        .argv
        .iter()
        .zip(invocation.argv.iter().skip(1))
        .filter(|(arg, _)| *arg == flag)
        .map(|(_, value)| value.clone())
        .collect()
}

/// The record of the session `outcome`'s run created.
fn record_of(cx: &pandra_ops::Context, outcome: &pandra_ops::RunOutcome) -> SessionRecord {
    let session = outcome.result.session_id.expect("a session");
    Sessions::open(cx.dirs())
        .expect("open the sessions")
        .read(&session)
        .expect("read the session")
        .expect("the session is recorded")
}

/// Makes the project's definition `text`, keeping the files beside it.
fn define(f: &RunFixture, text: &str) {
    fs::write(f.project().join("pandra.toml"), text).expect("write pandra.toml");
}

#[tokio::test]
async fn agents_md_comes_before_the_package_instructions() {
    let f = configured().await;
    write(
        &pandra_dir(&f),
        &[("AGENTS.md", b"\xef\xbb\xbfBe brief.\n\n")],
    );
    // A trailing blank line, which the join trims.
    write(
        &f.project(),
        &[("instructions.md", b"Review the change.\n\n")],
    );

    assert_completes(&f, &f.context(&[]), request()).await;

    assert_eq!(
        passed(&f, "--append-system-prompt-file"),
        "Be brief.\n\nReview the change.\n"
    );
}

/// Every source's text comes in the spec's order, whatever the configuration's, each part a blank
/// line from the next and the package's last.
#[tokio::test]
async fn the_sources_come_in_the_spec_s_order() {
    let f = RunFixture::new().await;
    f.configure("[defaults]\ninstruction-sources = [\"repo\", \"pandra\", \"home\"]\n");
    write(&claude_dir(&f), &[("CLAUDE.md", b"Home.\n")]);
    write(&pandra_dir(&f), &[("AGENTS.md", b"Pandra.\n")]);
    let repo = repository(&f);
    write(&repo, &[("CLAUDE.md", b"Repo.\n")]);
    write(&f.project(), &[("instructions.md", b"Package.\n")]);

    assert_completes(&f, &f.context(&claude_home(&f)), in_workspace(&repo)).await;

    assert_eq!(
        passed(&f, "--append-system-prompt-file"),
        "Home.\n\nPandra.\n\nRepo.\n\nPackage.\n"
    );
    // No block names `$CLAUDE_CONFIG_DIR`, so the launch gives no value for it.
    assert_eq!(
        arguments_after(&f, "--append-system-prompt"),
        Vec::<String>::new()
    );
}

/// The workspace decides the repository a run reads: a generated one has none, `--worktree` reads
/// the root of the current directory's work tree alone, and a run in a quest's worktree reads that
/// worktree.
#[tokio::test]
async fn the_workspace_decides_the_repository() {
    let f = RunFixture::new().await;
    f.configure("[defaults]\ninstruction-sources = [\"repo\"]\n");
    write(&f.project(), &[("instructions.md", b"Package.\n")]);
    link_git(&f.bin());
    let repo = GitFixture::init(&f.temp.path().join("R"));
    repo.write("CLAUDE.md", b"Root.\n");
    repo.write("a/CLAUDE.md", b"Below.\n");
    repo.commit_all("instructions");
    let cx = f.context_in(
        repo.path().join("a"),
        &[("GIT_CONFIG_NOSYSTEM", "1".to_owned())],
    );
    let run = async |workspace| {
        let request = RunRequest {
            reference: f.project().display().to_string(),
            workspace,
            ..request()
        };
        let outcome = f.run_in(&cx, request).await;
        assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
        (
            record_of(&cx, &outcome),
            passed(&f, "--append-system-prompt-file"),
        )
    };

    let (_, generated) = run(WorkspaceChoice::Generated).await;
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let (quest, _created, path) = quest_in_workspace(&sessions, 1, None);
    write(&path, &[("CLAUDE.md", b"Generated.\n")]);
    let (_, shared_generated) = run(WorkspaceChoice::Quest(quest)).await;
    let (_, from_worktree) = run(WorkspaceChoice::Worktree).await;
    let (quest, _created, path) = quest_in_workspace(&sessions, 2, Some(&repo));
    write(&path, &[("CLAUDE.md", b"Worktree.\n")]);
    let (_, shared) = run(WorkspaceChoice::Quest(quest)).await;

    assert_eq!(generated, "Package.\n", "a generated workspace");
    assert_eq!(
        shared_generated, "Package.\n",
        "a quest's generated workspace"
    );
    assert_eq!(from_worktree, "Root.\n\nPackage.\n", "--worktree");
    assert_eq!(shared, "Worktree.\n\nPackage.\n", "a quest's worktree");
}

/// A worktree session's root is its worktree, whatever its `.git` file holds later: an agent
/// that removes it does not widen the root to a work tree above, such as a home kept in Git.
#[tokio::test]
async fn a_worktree_s_root_stays_the_worktree() {
    let f = RunFixture::new().await;
    f.configure("[defaults]\ninstruction-sources = [\"repo\"]\n");
    write(&f.project(), &[("instructions.md", b"Package.\n")]);
    link_git(&f.bin());
    let repo = GitFixture::init(&f.temp.path().join("R"));
    repo.write("README.md", b"R.\n");
    repo.commit_all("first");
    let cx = f.context_in(
        repo.path().to_owned(),
        &[("GIT_CONFIG_NOSYSTEM", "1".to_owned())],
    );
    let run = async |workspace| {
        let request = RunRequest {
            reference: f.project().display().to_string(),
            workspace,
            ..request()
        };
        let outcome = f.run_in(&cx, request).await;
        assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
        (
            record_of(&cx, &outcome),
            passed(&f, "--append-system-prompt-file"),
        )
    };
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let (quest, _created, workspace) = quest_in_workspace(&sessions, 1, Some(&repo));
    let home = f.temp.path().join("home");
    write(
        &home,
        &[
            (".git/HEAD", b"ref: refs/heads/main\n"),
            ("secret.md", b"Secret.\n"),
        ],
    );
    fs::remove_file(workspace.join(".git")).expect("remove the worktree's .git");
    symlink(home.join("secret.md"), workspace.join("CLAUDE.md")).expect("link CLAUDE.md");

    let (_, shared) = run(WorkspaceChoice::Quest(quest)).await;

    assert_eq!(shared, "Package.\n");
}

/// A resumed session in a directory that loses its own `.git` reads that directory alone: a work
/// tree above it that does not track it, such as a home kept in Git, does not become its root.
#[tokio::test]
async fn an_untracked_workspace_stays_its_own_root_on_resume() {
    let f = RunFixture::new().await;
    f.configure("[defaults]\ninstruction-sources = [\"repo\"]\n");
    write(&f.project(), &[("instructions.md", b"Package.\n")]);
    link_git(&f.bin());
    let home = GitFixture::init(&f.temp.path().join("home"));
    home.write("secret.md", b"Secret.\n");
    home.commit_all("dotfiles");
    let clone = GitFixture::init(&home.path().join("clone"));
    clone.write("README.md", b"Clone.\n");
    clone.commit_all("first");
    let cx = f.context_in(
        clone.path().to_owned(),
        &[("GIT_CONFIG_NOSYSTEM", "1".to_owned())],
    );
    let first = f
        .run_in(
            &cx,
            RunRequest {
                reference: f.project().display().to_string(),
                ..in_workspace(clone.path())
            },
        )
        .await;
    assert_eq!(first.result.outcome, Outcome::Completed, "{}", f.events());
    fs::remove_dir_all(clone.path().join(".git")).expect("remove the clone's .git");
    symlink("../secret.md", clone.path().join("AGENTS.md")).expect("link AGENTS.md");

    let resumed = f
        .resume_in(
            &cx,
            ResumeRequest {
                session: SessionChoice::Named(
                    first.result.session_id.expect("a session").to_string(),
                ),
                prompt: ResumePrompt::Text("Again.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: pandra_ops::RunOptions::default(),
            },
        )
        .await;

    assert_eq!(resumed.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(passed(&f, "--append-system-prompt-file"), "Package.\n");
}

/// A repository file whose link leads outside the repository is left out with a warning that
/// names it, and the run goes on.
#[tokio::test]
async fn a_left_out_file_is_a_warning() {
    let f = RunFixture::new().await;
    f.configure("[defaults]\ninstruction-sources = [\"repo\"]\n");
    let repo = repository(&f);
    write(f.temp.path(), &[("outside.md", b"Not the repository's.\n")]);
    symlink(f.temp.path().join("outside.md"), repo.join("AGENTS.md")).expect("link AGENTS.md");
    let path = fs::canonicalize(&repo)
        .expect("canonical")
        .join("AGENTS.md");

    assert_completes(&f, &f.context(&[]), in_workspace(&repo)).await;

    let skipped: Vec<_> = f
        .warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::InstructionsFileSkipped)
        .map(|issue| issue.details)
        .collect();
    assert_eq!(
        skipped,
        [Some(
            json!({"source": "repo", "path": path.display().to_string()})
        )]
    );
}

/// The run record keeps one entry per source with text: its files and the digest of its text.
#[tokio::test]
async fn the_record_holds_each_source() {
    let f = RunFixture::new().await;
    f.configure(ALL);
    write(&claude_dir(&f), &[("CLAUDE.md", b"Home.\n")]);
    write(&pandra_dir(&f), &[("AGENTS.md", b"Pandra.\n")]);
    let repo = repository(&f);
    write(
        &repo,
        &[("CLAUDE.md", b"Repo.\n"), ("AGENTS.md", b"Agents.\n")],
    );
    let root = fs::canonicalize(&repo).expect("canonical");
    let cx = f.context(&claude_home(&f));

    let outcome = f.run_in(&cx, in_workspace(&repo)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let session = outcome.result.session_id.expect("a session");
    let path = |path: PathBuf| path.display().to_string();
    assert_eq!(
        last_run(&cx, &session).added.instructions,
        [
            RecordedInstructions {
                source: AddedSource::Home,
                paths: vec![path(claude_dir(&f).join("CLAUDE.md"))],
                sha256: Digest::sha256(b"Home.\n").hex(),
            },
            RecordedInstructions {
                source: AddedSource::Pandra,
                paths: vec![path(pandra_dir(&f).join("AGENTS.md"))],
                sha256: Digest::sha256(b"Pandra.\n").hex(),
            },
            RecordedInstructions {
                source: AddedSource::Repo,
                paths: vec![path(root.join("CLAUDE.md")), path(root.join("AGENTS.md"))],
                sha256: Digest::sha256(b"Repo.\n\nAgents.\n").hex(),
            },
        ]
    );
}

#[tokio::test]
async fn the_home_holds_the_pandra_level_skills_in_place_of_the_package_s() {
    let f = configured().await;
    let definition = fs::read_to_string(f.project().join("pandra.toml")).expect("read");
    define(
        &f,
        &format!(
            "{definition}\n[skills.review]\npath = \"skills/review\"\n\n[skills.lint]\npath = \"skills/lint\"\n"
        ),
    );
    let package_skill = b"---\nname: review\ndescription: d\n---\nThe package's.\n";
    write(
        &f.project(),
        &[
            ("skills/review/SKILL.md", package_skill),
            ("skills/lint/SKILL.md", &skill_md("lint")),
        ],
    );
    let mine = b"---\nname: review\ndescription: d\n---\nMine.\n";
    write(
        &pandra_dir(&f),
        &[
            ("skills/review/SKILL.md", mine),
            ("skills/extra/SKILL.md", &skill_md("extra")),
        ],
    );
    let cx = f.context(&[]);

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    let home = home_dir(
        &f.data_dir(),
        &outcome.result.session_id.expect("a session"),
    );
    let read = |name: &str| fs::read(home.join(format!("skills/{name}/SKILL.md")));
    assert_eq!(read("review").expect("the skill"), mine);
    assert_eq!(read("extra").expect("the skill"), skill_md("extra"));
    assert_eq!(read("lint").expect("the package's skill"), skill_md("lint"));
}

#[tokio::test]
async fn the_environment_follows_the_pandra_level_files() {
    let f = RunFixture::new().await;
    f.configure(ALL);
    let dir = pandra_dir(&f);
    write(
        &dir,
        &[
            ("AGENTS.md", b"Be brief.\n"),
            ("skills/extra/SKILL.md", &skill_md("extra")),
        ],
    );
    write(&claude_dir(&f), &[("CLAUDE.md", b"Home.\n")]);
    let cx = f.context(&claude_home(&f));
    let environment = async || {
        let outcome = f.run_in(&cx, request()).await;
        assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
        record_of(&cx, &outcome)
            .environment
            .expect("an environment")
    };

    let first = environment().await;
    let same = environment().await;
    write(&dir, &[("AGENTS.md", b"Be briefer.\n")]);
    let instructions_changed = environment().await;
    write(
        &dir,
        &[(
            "skills/extra/SKILL.md",
            b"---\nname: extra\ndescription: e\n---\n",
        )],
    );
    let skill_changed = environment().await;
    write(&claude_dir(&f), &[("CLAUDE.md", b"Home again.\n")]);
    let home_changed = environment().await;

    assert_eq!(first, same, "the same files");
    assert_ne!(first, instructions_changed, "another AGENTS.md");
    assert_ne!(instructions_changed, skill_changed, "another skill");
    assert_ne!(skill_changed, home_changed, "another home CLAUDE.md");
}

#[tokio::test]
async fn replace_takes_agents_md_alone() {
    let f = RunFixture::new().await;
    define(&f, "name = \"reviewer\"\n");
    let identity = fs::canonicalize(f.project()).expect("canonical");
    f.configure(&format!(
        "{ALL}\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
        identity.display()
    ));
    let repo = repository(&f);
    let cx = f.context(&claude_home(&f));

    let outcome = f.run_in(&cx, in_workspace(&repo)).await;
    assert_eq!(outcome.result.outcome, Outcome::Failed, "{}", f.events());
    let issues: Vec<IssueCode> = f.last_error().issues.iter().map(|i| i.code).collect();
    assert_eq!(issues, [IssueCode::InstructionsMissing], "no file");

    write(&repo, &[("AGENTS.md", b"Agents.\n")]);
    assert_completes(&f, &cx, in_workspace(&repo)).await;
    assert_eq!(
        passed(&f, "--system-prompt-file"),
        "Agents.\n",
        "the repository's alone"
    );

    fs::remove_file(repo.join("AGENTS.md")).expect("remove AGENTS.md");
    write(&pandra_dir(&f), &[("AGENTS.md", b"Be brief.\n")]);
    assert_completes(&f, &cx, in_workspace(&repo)).await;
    assert_eq!(
        passed(&f, "--system-prompt-file"),
        "Be brief.\n",
        "the Pandra-level alone"
    );
}

/// The record of the last run of `session`.
fn last_run(cx: &pandra_ops::Context, session: &SessionId) -> RunRecord {
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let record = sessions
        .read(session)
        .expect("read the session")
        .expect("the session is recorded");
    let run = record.runs.last().expect("a run");
    sessions
        .read_run(&run.run_id)
        .expect("read the run")
        .expect("the run is recorded")
}

/// What a record says of the `AGENTS.md` of `f` whose text, as the run passes it, is `text`.
fn recorded(f: &RunFixture, text: &str) -> RecordedInstructions {
    RecordedInstructions {
        source: AddedSource::Pandra,
        paths: vec![pandra_dir(f).join("AGENTS.md").display().to_string()],
        sha256: Digest::sha256(text.as_bytes()).hex(),
    }
}

#[tokio::test]
async fn a_claude_code_resume_records_the_first_launch_s_instructions_too() {
    let f = RunFixture::new().await;
    f.configure(
        "[defaults]\ninstruction-sources = [\"home\", \"pandra\"]\nskill-sources = [\"pandra\"]\n",
    );
    let dir = pandra_dir(&f);
    write(
        &dir,
        &[
            ("AGENTS.md", b"Be brief.\n"),
            ("skills/extra/SKILL.md", &skill_md("extra")),
        ],
    );
    write(&claude_dir(&f), &[("CLAUDE.md", b"Home.\n")]);
    let home = RecordedInstructions {
        source: AddedSource::Home,
        paths: vec![claude_dir(&f).join("CLAUDE.md").display().to_string()],
        sha256: Digest::sha256(b"Home.\n").hex(),
    };
    let cx = f.context(&claude_home(&f));
    let first = f.run_in(&cx, request()).await;
    assert_eq!(first.result.outcome, Outcome::Completed, "{}", f.events());
    let session = first.result.session_id.expect("a session");
    let launched = AddedRun {
        instruction_sources: vec![AddedSource::Home, AddedSource::Pandra],
        skill_sources: vec![AddedSource::Pandra],
        instructions: vec![home.clone(), recorded(&f, "Be brief.\n")],
        first_launch_instructions: Vec::new(),
        skills: vec!["extra".to_owned()],
    };
    assert_eq!(last_run(&cx, &session).added, launched);
    assert_eq!(
        record_of(&cx, &first).added_instructions,
        launched.instructions
    );
    write(&dir, &[("AGENTS.md", b"Be terse.\n")]);

    let resumed = f
        .resume_in(
            &cx,
            ResumeRequest {
                session: SessionChoice::Named(session.to_string()),
                prompt: ResumePrompt::Text("Again.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: pandra_ops::RunOptions::default(),
            },
        )
        .await;

    assert_eq!(resumed.result.outcome, Outcome::Completed, "{}", f.events());
    let added = last_run(&cx, &session).added;
    assert_eq!(
        added.instructions,
        [home.clone(), recorded(&f, "Be terse.\n")]
    );
    // The first launch's paths are in the session's record; the run keeps its digests only.
    let digests_only: Vec<RecordedInstructions> = launched
        .instructions
        .into_iter()
        .map(|instructions| RecordedInstructions {
            paths: Vec::new(),
            ..instructions
        })
        .collect();
    assert_eq!(added.first_launch_instructions, digests_only);
}
