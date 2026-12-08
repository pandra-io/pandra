//! What a run keeps `agy` from loading of the workspace: the items its manifests name, excluded
//! in the home's manifests; the rules and hooks that take Pandra's prefix and a plugin named like
//! Pandra's, which fail the run; and the plugins named like the agent's own, which stay in the run
//! with a warning.

use std::fs;
use std::path::Path;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{RunRequest, WorkspaceChoice, dry_run, dry_run_resume};
use pandra_protocol::{ErrorCode, InteractionMode, IssueCode, PermissionMode};
use pandra_test_support::{GitFixture, Scenario, Step, link_git};
use serde_json::{Value, json};

use super::{ANSWER, request};
use crate::common::{load_trusted, write_package};

/// A run of the project in its own directory, which the scan reads.
fn here(f: &RunFixture) -> RunRequest {
    RunRequest {
        workspace: WorkspaceChoice::Directory(f.project()),
        ..request()
    }
}
use crate::common::runs::RunFixture;

/// Writes each of `files`, a path below `dir` and its contents, with its folders.
fn write_all(dir: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the folders");
        fs::write(path, contents).expect("write the file");
    }
}

/// `agy`'s answer after it copies the home's `config/<manifest>` beside the program.
fn recording(manifest: &str) -> Scenario {
    let mut scenario = Scenario::agy_answer(ANSWER);
    scenario.steps.insert(
        0,
        Step::RecordFile {
            arg: format!("${{arg:--gemini_dir}}/config/{manifest}"),
            to: manifest.to_owned(),
        },
    );
    scenario
}

/// The names the copy of `manifest` excludes.
fn excluded(f: &RunFixture, manifest: &str) -> Value {
    let copy = fs::read(f.bin().join(manifest)).expect("the manifest's copy");
    let manifest: Value = serde_json::from_slice(&copy).expect("JSON");
    manifest["exclude"].clone()
}

/// A row's name, the manifest it checks, the files it writes, and the names excluded.
type ManifestRow<'a> = (&'a str, &'a str, Vec<(&'a str, &'a str)>, Value);

/// What each kind of manifest entry names is excluded in the home's manifest of its kind.
#[tokio::test]
async fn what_a_manifest_names_is_excluded() {
    let skill = "---\nname: s\ndescription: d\n---\n";
    let rows: [ManifestRow<'_>; 6] = [
        (
            "a folder of skills an entry names",
            "skills.json",
            vec![
                (
                    ".agents/skills.json",
                    r#"{"entries": [{"path": "tools/skills"}]}"#,
                ),
                ("tools/skills/lint/SKILL.md", skill),
            ],
            json!(["lint"]),
        ),
        (
            "an entry that is one skill's folder",
            "skills.json",
            vec![
                (
                    ".agents/skills.json",
                    r#"{"entries": [{"path": "tools/one"}]}"#,
                ),
                ("tools/one/SKILL.md", skill),
                ("tools/one/inner/SKILL.md", skill),
            ],
            json!(["one"]),
        ),
        (
            "a skill include_only names two levels below the entry",
            "skills.json",
            vec![
                (
                    ".agents/skills.json",
                    r#"{"entries": [{"path": "tools", "include_only": ["database/migrate-schema"]}]}"#,
                ),
                ("tools/database/migrate-schema/SKILL.md", skill),
            ],
            json!(["database", "migrate-schema"]),
        ),
        (
            "an agent an entry names",
            "agents.json",
            vec![
                (
                    ".agents/agents.json",
                    r#"{"entries": [{"path": "tools/rev.md"}]}"#,
                ),
                ("tools/rev.md", "Review.\n"),
            ],
            json!(["rev", "rev.md"]),
        ),
        (
            "a rule of a manifest two inherits down",
            "rules.json",
            vec![
                (
                    ".agents/rules.json",
                    r#"{"inherits": [{"path": "cfg/one/.agents/rules.json"}]}"#,
                ),
                (
                    "cfg/one/.agents/rules.json",
                    r#"{"inherits": [{"path": "two/.agents/rules.json"}]}"#,
                ),
                (
                    "cfg/one/two/.agents/rules.json",
                    r#"{"entries": [{"path": "rules"}]}"#,
                ),
                ("cfg/one/two/rules/r.md", "Rule.\n"),
            ],
            json!(["r", "r.md"]),
        ),
        (
            "a path that starts with ~, a folder below the root",
            "skills.json",
            vec![
                (
                    ".agents/skills.json",
                    r#"{"entries": [{"path": "~/shared/skills"}]}"#,
                ),
                ("~/shared/skills/kept/SKILL.md", skill),
            ],
            json!(["kept"]),
        ),
    ];
    for (row, manifest, files, expected) in rows {
        let f = RunFixture::builder()
            .program("agy")
            .scenario(&recording(manifest))
            .build()
            .await;
        write_all(&f.project(), &files);
        // A folder of the same name in the home, which `~` does not reach.
        write_all(
            &f.temp.path().join("home"),
            &[("shared/skills/home-skill/SKILL.md", skill)],
        );

        let outcome = f.run(here(&f)).await;

        f.assert_ok(&outcome);
        assert_eq!(excluded(&f, manifest), expected, "{row}");
    }
}

/// A rule or a hook that takes Pandra's own prefix, or a plugin named like Pandra's, fails the run
/// before anything is prepared, naming its file.
#[tokio::test]
async fn a_rule_hook_or_plugin_named_like_pandra_s_own_fails_the_run() {
    let rows: [(&str, &str, &str, &str, &str); 3] = [
        (
            "a rule",
            ".agents/rules/pandra-1.md",
            "Rule.\n",
            ".agents/rules/pandra-1.md",
            "pandra-1",
        ),
        (
            "a hook",
            ".agents/hooks.json",
            r#"{"pandra-prompt": {}}"#,
            ".agents/hooks.json",
            "pandra-prompt",
        ),
        (
            "a plugin",
            ".agents/plugins/pandra/.antigravity-plugin/plugin.json",
            "{}",
            ".agents/plugins/pandra",
            "pandra",
        ),
    ];
    for (row, path, contents, file, name) in rows {
        let f = RunFixture::builder()
            .program("agy")
            .scenario(&Scenario::agy_answer(ANSWER))
            .build()
            .await;
        write_all(&f.project(), &[(path, contents)]);

        let outcome = f.run(here(&f)).await;

        assert_eq!(outcome.exit_code(), 1, "{row}");
        let error = f.last_error();
        assert_eq!(error.code, ErrorCode::PreflightFailed, "{row}");
        let taken: Vec<(IssueCode, Option<Value>)> = (error.issues.iter())
            .map(|issue| (issue.code, issue.details.clone()))
            .collect();
        assert_eq!(
            taken,
            [(
                IssueCode::WorkspaceNameTaken,
                Some(json!({"file": file, "name": name}))
            )],
            "{row}"
        );
        assert!(f.conversations().is_empty(), "{row}: agy never started");
    }
}

/// The details of each warning of `codes` the run gave, in order.
fn warned(f: &RunFixture, codes: &[IssueCode]) -> Vec<(IssueCode, Option<Value>)> {
    (f.warnings().into_iter())
        .filter(|warning| codes.contains(&warning.code))
        .map(|warning| (warning.code, warning.details))
        .collect()
}

/// Every workspace skill is excluded by its name, those named like the run's own included, since
/// the run's skills are in Pandra's plugin, whose skills an exclusion by name does not hide (probe
/// of `agy` 1.5.25), and no warning names them.
#[tokio::test]
async fn every_workspace_skill_is_excluded_and_the_run_s_stay_in_pandra_s_plugin() {
    let skill = |name: &str| format!("---\nname: {name}\ndescription: d\n---\n");
    let mut scenario = recording("skills.json");
    scenario.steps.insert(
        0,
        Step::RecordFile {
            arg: "${arg:--gemini_dir}/config/plugins/pandra/skills/review/SKILL.md".to_owned(),
            to: "review.md".to_owned(),
        },
    );
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&scenario)
        .build()
        .await;
    write_all(
        &f.project(),
        &[("skills/review/SKILL.md", &skill("review"))],
    );
    f.define("\n[skills.review]\npath = \"skills/review\"\n");
    write_all(
        &f.project(),
        &[
            (".agents/skills/pandra/SKILL.md", &skill("pandra")),
            (
                ".agents/skills/review/SKILL.md",
                "---\nname: review\ndescription: workspace\n---\n",
            ),
            (".agents/skills/lint/SKILL.md", &skill("lint")),
        ],
    );

    let outcome = f.run(here(&f)).await;

    f.assert_ok(&outcome);
    // In the order the file system lists the folders.
    let mut names: Vec<String> =
        serde_json::from_value(excluded(&f, "skills.json")).expect("a list of names");
    names.sort();
    assert_eq!(names, ["lint", "pandra", "review"]);
    assert_eq!(
        fs::read_to_string(f.bin().join("review.md")).expect("the run's skill's copy"),
        skill("review")
    );
    assert_eq!(warned(&f, &[IssueCode::WorkspaceNamesShared]), []);
}

/// A workspace plugin named like one of the agent's plugins is left in and warned of, and since
/// Pandra does not read the servers it brings, the run treats the workspace's servers as unknown,
/// as an incomplete scan does; the workspace's other plugins are still excluded.
#[tokio::test]
async fn a_plugin_named_like_one_the_run_gives_warns_and_marks_the_servers_unknown() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&recording("plugins.json"))
        .build()
        .await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("ns.agent.tar");
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"tools": ["b"]},
            "skills": ["b"],
        }),
        &[("skills/b/SKILL.md", "---\nname: b\ndescription: d\n---\n")],
    );
    load_trusted(&cx, &file, "ns").await;
    write_all(
        &f.project(),
        &[
            (
                ".agents/plugins/tools/.antigravity-plugin/plugin.json",
                "{}",
            ),
            (
                ".agents/plugins/other/.antigravity-plugin/plugin.json",
                "{}",
            ),
        ],
    );
    let request = RunRequest {
        reference: "ns".to_owned(),
        ..here(&f)
    };

    let outcome = f.run_in(&cx, request).await;

    f.assert_ok(&outcome);
    assert_eq!(excluded(&f, "plugins.json"), json!(["other"]));
    assert_eq!(
        warned(
            &f,
            &[
                IssueCode::WorkspaceNamesShared,
                IssueCode::WorkspaceScanIncomplete
            ]
        ),
        [
            (
                IssueCode::WorkspaceScanIncomplete,
                Some(
                    json!({"reason": "it does not read what the workspace's plugin tools brings"})
                )
            ),
            (
                IssueCode::WorkspaceNamesShared,
                Some(json!({
                    "items": [{"file": ".agents/plugins/tools", "name": "tools"}],
                    "identity": ["Plugin: .agents/plugins/tools (tools)"],
                }))
            ),
        ]
    );
}

/// A namespace that spells `pandra` in another case shares Pandra's plugin, so a workspace plugin
/// of the namespace's spelling is excluded by its name, with no warning.
#[tokio::test]
async fn a_plugin_named_like_a_namespace_in_pandra_s_plugin_is_excluded() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&recording("plugins.json"))
        .build()
        .await;
    let cx = f.context(&[]);
    let file = f.temp.path().join("ns.agent.tar");
    write_package(
        &file,
        &json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
            "namespaces": {"Pandra": ["b"]},
            "skills": ["b"],
        }),
        &[("skills/b/SKILL.md", "---\nname: b\ndescription: d\n---\n")],
    );
    load_trusted(&cx, &file, "ns").await;
    write_all(
        &f.project(),
        &[(
            ".agents/plugins/Pandra/.antigravity-plugin/plugin.json",
            "{}",
        )],
    );
    let request = RunRequest {
        reference: "ns".to_owned(),
        ..here(&f)
    };

    let outcome = f.run_in(&cx, request).await;

    f.assert_ok(&outcome);
    assert_eq!(excluded(&f, "plugins.json"), json!(["Pandra"]));
    assert_eq!(
        warned(
            &f,
            &[
                IssueCode::WorkspaceNamesShared,
                IssueCode::WorkspaceScanIncomplete
            ]
        ),
        []
    );
}

/// A resume scans the workspace its session recorded, not the current directory.
#[tokio::test]
async fn a_resume_scans_the_recorded_workspace() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .build()
        .await;
    write_all(
        &f.project(),
        &[(".agents/mcp_config.json", r#"{"mcpServers": {"kept": {}}}"#)],
    );
    let elsewhere = f.temp.path().join("elsewhere");
    write_all(
        &elsewhere,
        &[(
            ".agents/mcp_config.json",
            r#"{"mcpServers": {"other": {}}}"#,
        )],
    );
    let created = f.run(here(&f)).await;
    f.assert_ok(&created);
    let resume = ResumeRequest {
        session: SessionChoice::Named(created.result.session_id.expect("a session").to_string()),
        prompt: ResumePrompt::Text("Again?".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::Auto),
            ..pandra_ops::RunOptions::default()
        },
    };

    let document = dry_run_resume(&f.context_in(elsewhere, &[]), resume)
        .await
        .expect("a plan");

    let servers: Vec<Value> = (document.warnings.into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
        .filter_map(|warning| warning.details.map(|details| details["servers"].clone()))
        .collect();
    assert_eq!(servers, [json!(["kept"])]);
}

/// A repository `R` beside the project, with Git on the fixture's `PATH`, holding `files` in one
/// commit.
fn repository(f: &RunFixture, files: &[(&str, &str)]) -> GitFixture {
    link_git(&f.bin());
    let repo = GitFixture::init(&f.temp.path().join("R"));
    for (path, contents) in files {
        repo.write(path, contents.as_bytes());
    }
    repo.commit_all("files");
    repo
}

/// A `--worktree` run of the project from the current directory.
fn worktree(f: &RunFixture) -> RunRequest {
    RunRequest {
        reference: f.project().display().to_string(),
        workspace: WorkspaceChoice::Worktree,
        ..request()
    }
}

/// A `--worktree` dry run reads no commit, so it names no committed server and says so, while the
/// run warns of it before anything is prepared.
#[tokio::test]
async fn a_worktree_dry_run_reads_no_commit_and_its_run_does() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .build()
        .await;
    let repo = repository(
        &f,
        &[(".agents/mcp_config.json", r#"{"mcpServers": {"db": {}}}"#)],
    );
    let cx = f.context_in(repo.path().to_path_buf(), &[]);

    let document = dry_run(&cx, worktree(&f)).await.expect("a plan");
    let outcome = f.run_in(&cx, worktree(&f)).await;

    let codes: Vec<(IssueCode, Option<Value>)> = (document.warnings.iter())
        .filter(|warning| {
            matches!(
                warning.code,
                IssueCode::WorkspaceMcpServers | IssueCode::WorkspaceScanIncomplete
            )
        })
        .map(|warning| (warning.code, warning.details.clone()))
        .collect();
    assert_eq!(
        codes,
        [(
            IssueCode::WorkspaceScanIncomplete,
            Some(json!({"reason": "a dry run does not read the commit the worktree starts from"}))
        )]
    );
    f.assert_ok(&outcome);
    let servers: Vec<Value> = (f.warnings().into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
        .filter_map(|warning| warning.details.map(|details| details["servers"].clone()))
        .collect();
    assert_eq!(servers, [json!(["db"])]);
}

/// A `--worktree` run reads the commit it starts from, not the working tree: a committed rule the
/// working tree deleted is excluded, a committed rule named like Pandra's own fails the run, and
/// one only the working tree holds does not.
#[tokio::test]
async fn a_worktree_run_reads_the_commit() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&recording("rules.json"))
        .build()
        .await;
    let repo = repository(&f, &[(".agents/rules/x.md", "Rule.\n")]);
    fs::remove_file(repo.path().join(".agents/rules/x.md")).expect("delete it");
    write_all(
        repo.path(),
        &[(".agents/rules/pandra-1.md", "Untracked.\n")],
    );
    let cx = f.context_in(repo.path().to_path_buf(), &[]);

    let outcome = f.run_in(&cx, worktree(&f)).await;

    f.assert_ok(&outcome);
    assert_eq!(excluded(&f, "rules.json"), json!(["x", "x.md"]));
}

/// A committed rule named like Pandra's own fails a `--worktree` run before the worktree is made,
/// though the working tree deleted it.
#[tokio::test]
async fn a_committed_rule_named_like_pandra_s_own_fails_a_worktree_run() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .build()
        .await;
    let repo = repository(&f, &[(".agents/rules/pandra-1.md", "Rule.\n")]);
    fs::remove_file(repo.path().join(".agents/rules/pandra-1.md")).expect("delete it");
    let cx = f.context_in(repo.path().to_path_buf(), &[]);

    let outcome = f.run_in(&cx, worktree(&f)).await;

    assert_eq!(outcome.exit_code(), 1);
    let codes: Vec<IssueCode> = f
        .last_error()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::WorkspaceNameTaken]);
    assert!(f.conversations().is_empty(), "agy never started");
    let worktrees = repo.git(&["worktree", "list", "--porcelain"]);
    assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
}

/// A `--worktree` run's manifest that names the checkout's folder by its absolute path is read
/// from the file system, as `agy` in the worktree reads it, so a skill the checkout holds
/// uncommitted is excluded.
#[tokio::test]
async fn a_worktree_run_reads_an_absolute_path_from_the_checkout() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&recording("skills.json"))
        .build()
        .await;
    let checkout = f.temp.path().join("R");
    let manifest = json!({"entries": [{"path": checkout.join("shared/skills")}]}).to_string();
    let repo = repository(&f, &[(".agents/skills.json", &manifest)]);
    write_all(
        repo.path(),
        &[(
            "shared/skills/u/SKILL.md",
            "---\nname: u\ndescription: d\n---\n",
        )],
    );
    let cx = f.context_in(repo.path().to_path_buf(), &[]);

    let outcome = f.run_in(&cx, worktree(&f)).await;

    f.assert_ok(&outcome);
    assert_eq!(excluded(&f, "skills.json"), json!(["u"]));
}

/// A `--worktree` run's personal folder named by an absolute path is read from the file system,
/// as `agy` in the worktree reads it, so a server the checkout holds uncommitted there warns.
#[tokio::test]
async fn a_worktree_run_reads_an_absolute_personal_folder_from_the_checkout() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .build()
        .await;
    let personal = f.temp.path().join("R/people/ada");
    let config = json!({"personal_customization_dir": personal}).to_string();
    let repo = repository(&f, &[(".gemini/config.json", &config)]);
    write_all(
        repo.path(),
        &[(
            "people/ada/.agents/mcp_config.json",
            r#"{"mcpServers": {"notes": {}}}"#,
        )],
    );
    let cx = f.context_in(repo.path().to_path_buf(), &[]);

    let outcome = f.run_in(&cx, worktree(&f)).await;

    f.assert_ok(&outcome);
    let servers: Vec<Value> = (f.warnings().into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
        .filter_map(|warning| warning.details.map(|details| details["servers"].clone()))
        .collect();
    assert_eq!(servers, [json!(["notes"])]);
}

/// The 4 MiB a scan reads in all counts every file of a `--worktree` run's commit: five manifests
/// of 900 KiB each, each within its own bound, stop the scan, which warns.
#[tokio::test]
async fn a_worktree_run_s_commit_shares_the_scan_s_bytes() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .build()
        .await;
    let manifest = json!({"entries": [], "pad": "x".repeat(900 * 1024)}).to_string();
    let files: Vec<(&str, &str)> = [
        ".agents/skills.json",
        ".agents/rules.json",
        ".agents/agents.json",
        ".agents/plugins.json",
        ".agent/skills.json",
    ]
    .into_iter()
    .map(|path| (path, manifest.as_str()))
    .collect();
    let repo = repository(&f, &files);
    let cx = f.context_in(repo.path().to_path_buf(), &[]);

    let outcome = f.run_in(&cx, worktree(&f)).await;

    f.assert_ok(&outcome);
    let incomplete = (f.warnings().into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceScanIncomplete)
        .count();
    assert_eq!(incomplete, 1);
}
