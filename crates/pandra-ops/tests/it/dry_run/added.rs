//! The Pandra-level part of the plan: the sources with their origins, the instructions, the
//! skills, what preparing them removes, the skills left out, and the files that exist.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use pandra_ops::{WorkspaceChoice, dry_run};
use pandra_package::Digest;
use pandra_protocol::{
    AddedFiles, AddedSource, DryRunDocument, FoundFiles, HarnessKind, IssueCode, LeftOutFile,
    LeftOutReason, PlannedPreload, RecordedInstructions, RemovedItem, ValueOriginKind,
};
use pandra_test_support::{GitFixture, link_git};

use super::{Fixture, request};
use crate::common::write;

#[tokio::test]
async fn the_plan_lists_what_the_sources_add() {
    let f = Fixture::new("").await;
    let dir = f.temp.path();
    fs::write(dir.join("AGENTS.md"), "Be brief.\n").expect("write AGENTS.md");
    for (name, front_matter) in [
        (
            "decide",
            "name: decide\ndescription: d\nhooks:\n  PreToolUse: []",
        ),
        ("pandra", "name: pandra\ndescription: d"),
    ] {
        fs::create_dir_all(dir.join("skills").join(name)).expect("create the skill");
        let text = format!("---\n{front_matter}\n---\nBody.\n");
        fs::write(dir.join("skills").join(name).join("SKILL.md"), text).expect("write SKILL.md");
    }

    let document = dry_run(&f.cx, {
        let mut request = request();
        request.options.skill_sources = Some(vec![AddedSource::Pandra]);
        request
    })
    .await
    .expect("a plan");

    // No instruction source by default, so the run gets no instructions, while the plan still
    // lists the files that exist, every skill directory included.
    let added = &document.plan.added;
    assert_eq!(added.instruction_sources.value, []);
    assert_eq!(
        added.instruction_sources.origin.kind,
        ValueOriginKind::Default
    );
    assert_eq!(added.instructions, []);
    assert_eq!(
        added.files,
        AddedFiles {
            instructions: vec![FoundFiles {
                source: AddedSource::Pandra,
                paths: vec![dir.join("AGENTS.md").display().to_string()],
            }],
            pandra_skills: vec!["decide".to_owned(), "pandra".to_owned()],
            home_skills: None,
        }
    );
    assert_eq!(added.skill_sources.value, [AddedSource::Pandra]);
    assert_eq!(added.skill_sources.origin.kind, ValueOriginKind::Flag);
    assert_eq!(added.skills, ["decide"]);
    assert_eq!(
        added.removed,
        [RemovedItem::Hooks {
            skill: "decide".to_owned()
        }]
    );
    let left_out: Vec<_> = document
        .warnings
        .iter()
        .map(|issue| {
            (
                issue.code,
                issue.details.as_ref().map(|d| d["skill"].clone()),
            )
        })
        .collect();
    assert_eq!(
        left_out,
        [(
            IssueCode::PandraSkillInvalid,
            Some(serde_json::json!("pandra"))
        )]
    );

    // With the source, the plan has the instructions and their digest.
    let document = dry_run(&f.cx, {
        let mut request = request();
        request.options.instruction_sources = Some(vec![AddedSource::Pandra]);
        request
    })
    .await
    .expect("a plan");
    assert_eq!(
        document.plan.added.instructions,
        [RecordedInstructions {
            source: AddedSource::Pandra,
            paths: vec![dir.join("AGENTS.md").display().to_string()],
            sha256: Digest::sha256(b"Be brief.\n").hex(),
        }]
    );
}

/// A repository `R` beside the project, with Git on `PATH`; its canonical path.
fn repository(f: &Fixture) -> PathBuf {
    let repo = f.temp.path().join("R");
    link_git(&f.temp.path().join("bin"));
    GitFixture::init(&repo);
    fs::canonicalize(repo).expect("canonical")
}

/// A dry run with `sources` for instructions, in `workspace`.
async fn plan(
    f: &Fixture,
    sources: Vec<AddedSource>,
    workspace: WorkspaceChoice,
) -> DryRunDocument {
    dry_run(&f.cx, {
        let mut request = request();
        request.reference = f.temp.path().join("reviewer").display().to_string();
        request.options.instruction_sources = Some(sources);
        request.workspace = workspace;
        request
    })
    .await
    .expect("a plan")
}

/// The configuration problems of `document`.
fn invalid(document: &DryRunDocument) -> Vec<String> {
    document
        .problems
        .iter()
        .filter(|problem| problem.issue.code == IssueCode::ConfigurationInvalid)
        .map(|problem| problem.issue.message.clone())
        .collect()
}

/// Every source's files are listed, a chosen source's as the run reads them and the others'
/// unread, and the files a chosen source leaves out are listed with their reasons, while only
/// the ones that warn are warnings.
#[tokio::test]
async fn the_plan_lists_each_source() {
    let f = Fixture::new("").await;
    let home = f.temp.path().join("home/.claude");
    write(&home, &[("CLAUDE.md", b"Home.\n")]);
    write(
        f.temp.path(),
        &[("AGENTS.md", b"Pandra.\n"), ("outside.md", b"Out.\n")],
    );
    let repo = repository(&f);
    write(&repo, &[("AGENTS.md", b"\xff\xfe\n")]);
    let path = |path: PathBuf| path.display().to_string();
    let found = |source, paths: Vec<PathBuf>| FoundFiles {
        source,
        paths: paths.into_iter().map(path).collect(),
    };

    // A source not chosen is listed without being read, so its broken file stops nothing.
    let document = plan(
        &f,
        vec![AddedSource::Home],
        WorkspaceChoice::Directory(repo.clone()),
    )
    .await;
    let added = &document.plan.added;
    assert_eq!(invalid(&document), Vec::<String>::new());
    let sources: Vec<_> = added.instructions.iter().map(|i| i.source).collect();
    assert_eq!(sources, [AddedSource::Home]);
    assert_eq!(
        added.files.instructions,
        [
            found(AddedSource::Home, vec![home.join("CLAUDE.md")]),
            found(AddedSource::Pandra, vec![f.temp.path().join("AGENTS.md")]),
            found(AddedSource::Repo, vec![repo.join("AGENTS.md")]),
        ]
    );
    assert_eq!(added.left_out, []);

    // A chosen repository lists what it leaves out, and warns only of the link.
    write(
        &repo,
        &[
            ("AGENTS.md", b"Agents.\n"),
            (".claude/rules/some.md", b"---\npaths: src/**\n---\nSome.\n"),
        ],
    );
    symlink(
        f.temp.path().join("outside.md"),
        repo.join(".claude/AGENTS.md"),
    )
    .expect("link .claude/AGENTS.md");
    let document = plan(
        &f,
        vec![AddedSource::Home, AddedSource::Repo],
        WorkspaceChoice::Directory(repo.clone()),
    )
    .await;
    let added = &document.plan.added;
    let sources: Vec<_> = added.instructions.iter().map(|i| i.source).collect();
    assert_eq!(sources, [AddedSource::Home, AddedSource::Repo]);
    let left_out = |relative: &str, reason| LeftOutFile {
        source: AddedSource::Repo,
        path: path(repo.join(relative)),
        reason,
    };
    assert_eq!(
        added.left_out,
        [
            left_out(".claude/AGENTS.md", LeftOutReason::OutsideRoot),
            left_out(".claude/rules/some.md", LeftOutReason::PathsRule),
        ]
    );
    let warned: Vec<_> = document
        .warnings
        .iter()
        .filter(|issue| issue.code == IssueCode::InstructionsFileSkipped)
        .map(|issue| issue.details.as_ref().map(|d| d["path"].clone()))
        .collect();
    assert_eq!(
        warned,
        [Some(serde_json::json!(path(
            repo.join(".claude/AGENTS.md")
        )))]
    );
}

/// A chosen source that gives no text still lists the files it found, as one not chosen does:
/// a blank home file, and a repository whose only rule applies to some paths.
#[tokio::test]
async fn a_chosen_source_without_text_lists_its_files() {
    let f = Fixture::new("").await;
    let home = f.temp.path().join("home/.claude");
    write(&home, &[("CLAUDE.md", b" \n")]);
    let repo = repository(&f);
    write(
        &repo,
        &[(".claude/rules/some.md", b"---\npaths: src/**\n---\nSome.\n")],
    );

    let document = plan(
        &f,
        vec![AddedSource::Home, AddedSource::Repo],
        WorkspaceChoice::Directory(repo.clone()),
    )
    .await;

    let added = &document.plan.added;
    assert_eq!(added.instructions, []);
    assert_eq!(
        added.files.instructions,
        [
            FoundFiles {
                source: AddedSource::Home,
                paths: vec![home.join("CLAUDE.md").display().to_string()],
            },
            FoundFiles {
                source: AddedSource::Repo,
                paths: vec![repo.join(".claude/rules/some.md").display().to_string()],
            },
        ]
    );
}

/// A worktree's plan reads the repository root of the current directory, not the directory.
#[tokio::test]
async fn a_worktree_plan_reads_the_root() {
    let f = Fixture::new("").await;
    let repo = repository(&f);
    write(
        &repo,
        &[("CLAUDE.md", b"Root.\n"), ("a/CLAUDE.md", b"Below.\n")],
    );
    let cx = f.cx_at(repo.join("a"), Vec::new());

    let document = dry_run(&cx, {
        let mut request = request();
        request.reference = f.temp.path().join("reviewer").display().to_string();
        request.options.instruction_sources = Some(vec![AddedSource::Repo]);
        request.workspace = WorkspaceChoice::Worktree;
        request
    })
    .await
    .expect("a plan");

    let root = vec![repo.join("CLAUDE.md").display().to_string()];
    let added = &document.plan.added;
    let paths: Vec<_> = added.instructions.iter().map(|i| i.paths.clone()).collect();
    assert_eq!(paths, std::slice::from_ref(&root));
    assert_eq!(
        added.files.instructions,
        [FoundFiles {
            source: AddedSource::Repo,
            paths: root,
        }]
    );
}

/// The plan names the user's skills directory on a harness that has one, and none on another.
#[tokio::test]
async fn the_plan_names_the_home_skills() {
    let f = Fixture::new("").await;
    let home_skills = async |harness| {
        let document = dry_run(&f.cx, {
            let mut request = request();
            request.harness = Some(harness);
            request
        })
        .await
        .expect("a plan");
        document.plan.added.files.home_skills
    };

    assert_eq!(
        home_skills(HarnessKind::Codex).await,
        Some(
            f.temp
                .path()
                .join("home/.agents/skills")
                .display()
                .to_string()
        ),
        "codex"
    );
    assert_eq!(
        home_skills(HarnessKind::ClaudeCode).await,
        None,
        "claude-code"
    );
}

/// A plan with `skill-guide` in `[defaults]` gives the guide on Claude Code and leaves it out on
/// Codex, without a warning.
#[tokio::test]
async fn the_guide_is_left_out_on_codex() {
    let f = Fixture::new("[defaults]\ninstruction-sources = [\"skill-guide\"]\n").await;
    for (harness, sources) in [
        (HarnessKind::ClaudeCode, vec![AddedSource::SkillGuide]),
        (HarnessKind::Codex, vec![]),
    ] {
        let document = dry_run(&f.cx, {
            let mut request = request();
            request.harness = Some(harness);
            request
        })
        .await
        .expect("a plan");

        let added = &document.plan.added;
        assert_eq!(added.instruction_sources.value, [AddedSource::SkillGuide]);
        let given: Vec<AddedSource> = added.instructions.iter().map(|i| i.source).collect();
        assert_eq!(given, sources, "{harness}");
        assert_eq!(document.warnings, [], "{harness}");
    }
}

/// The plan's `preload` lists each preloaded skill with the size of its `SKILL.md`, then each entry
/// the run does not install, a skill of its name under another namespace included, with the key
/// that chose the list; an empty list plans nothing.
#[tokio::test]
async fn dry_run_shows_each_preload_with_its_size() {
    let f = Fixture::new("").await;
    let project = f.temp.path().join("reviewer");
    let definition = project.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        format!(
            "{text}\n[skills.review]\npath = \"skills/review\"\n\n\
             [plugins.superpowers]\npath = \"superpowers\"\n"
        ),
    )
    .expect("write pandra.toml");
    write(
        &project,
        &[
            (
                "skills/review/SKILL.md",
                b"---\nname: review\ndescription: d\n---\nReview.\n",
            ),
            (
                "superpowers/skills/brainstorming/SKILL.md",
                b"---\nname: brainstorming\ndescription: d\n---\nThink.\n",
            ),
        ],
    );
    let identity = fs::canonicalize(&project).expect("the project");
    let config = f.temp.path().join("config.toml");
    let rows = [
        (
            "the agent's list",
            format!(
                "[defaults]\npreload-skills = [\"simplify\"]\n\n[agents.\"{}\"]\n\
                 preload-skills = [\"typo\", \"review\", \"other:brainstorming\"]\n",
                identity.display()
            ),
            vec![
                PlannedPreload {
                    name: "review".to_owned(),
                    bytes: Some(44),
                },
                PlannedPreload {
                    name: "typo".to_owned(),
                    bytes: None,
                },
                // The run installs `brainstorming` under the namespace `superpowers` only.
                PlannedPreload {
                    name: "other:brainstorming".to_owned(),
                    bytes: None,
                },
            ],
            ValueOriginKind::Agent,
        ),
        (
            "an empty list",
            "[defaults]\npreload-skills = []\n".to_owned(),
            vec![],
            ValueOriginKind::Defaults,
        ),
    ];
    for (row, text, want, origin) in rows {
        fs::write(&config, text).expect("write the configuration");

        let document = dry_run(&f.cx, request()).await.expect("a plan");

        let preload = &document.plan.added.preload_skills;
        assert_eq!(preload.value, want, "{row}");
        assert_eq!(preload.origin.kind, origin, "{row}");
    }
}
