//! What the checks find in a workspace that `agy` reads on its own, through a dry run.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{EnvFlag, RunOptions, RunRequest, WorkspaceChoice, dry_run, dry_run_resume};
use pandra_package::Digest;
use pandra_protocol::{Backend, InteractionMode, IssueCode};
use pandra_state::{DiskId, LockAttempt, SessionVm};
use serde_json::{Value, json};

use super::{ANSWER, request};
use crate::common::runs::RunFixture;
use crate::common::vm::with_guest;
use pandra_ops::ContextOptions;
use pandra_test_support::{GitFixture, Scenario, TempDir, link_git};

/// Writes `contents` at `path`, below `dir`, with its folders.
fn write(dir: &Path, path: &str, contents: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the folders");
    fs::write(path, contents).expect("write the file");
}

/// The details of each warning of `code` that a dry run in the project's directory gives.
async fn warned(f: &RunFixture, code: IssueCode) -> Vec<Value> {
    warned_in(f, code, request()).await
}

/// [`warned`] for `request`.
async fn warned_in(f: &RunFixture, code: IssueCode, request: RunRequest) -> Vec<Value> {
    let request = RunRequest {
        workspace: WorkspaceChoice::Directory(f.project()),
        ..request
    };
    let document = dry_run(&f.context(&[]), request).await.expect("a plan");
    (document.warnings.into_iter())
        .filter(|warning| warning.code == code)
        .filter_map(|warning| warning.details)
        .collect()
}

/// A row of a dry-run workspace scan check: its label, workspace setup, warning code, and expected
/// warning details.
struct ScanRow {
    label: &'static str,
    setup: fn(&RunFixture),
    code: IssueCode,
    expected: Vec<Value>,
}

async fn assert_scan_rows(rows: &[ScanRow]) {
    for row in rows {
        let f = RunFixture::builder().program("agy").build().await;
        (row.setup)(&f);

        assert_eq!(warned(&f, row.code).await, row.expected, "{}", row.label);
    }
}

#[tokio::test]
async fn mcp_file_scan_warnings() {
    let rows = [
        ScanRow {
            label: "a linked mcp file warns with the servers of its target",
            setup: |f| {
                let project = f.project();
                write(
                    &project,
                    "shared/mcp.json",
                    r#"{"mcpServers": {"a": {}, "b": {}}}"#,
                );
                fs::create_dir(project.join(".agents")).expect("create .agents");
                symlink(
                    "../shared/mcp.json",
                    project.join(".agents/mcp_config.json"),
                )
                .expect("link");
            },
            code: IssueCode::WorkspaceMcpServers,
            expected: vec![json!({
                "file": ".agents/mcp_config.json",
                "servers": ["a", "b"],
                "identity": ["File: .agents/mcp_config.json (servers: a, b)"],
            })],
        },
        ScanRow {
            label: "a linked mcp file out of the workspace warns that it could not be read",
            setup: |f| {
                let project = f.project();
                write(
                    f.temp.path(),
                    "outside.json",
                    r#"{"mcpServers": {"a": {}}}"#,
                );
                fs::create_dir(project.join(".agents")).expect("create .agents");
                symlink(
                    f.temp.path().join("outside.json"),
                    project.join(".agents/mcp_config.json"),
                )
                .expect("link");
            },
            code: IssueCode::WorkspaceMcpServers,
            expected: vec![json!({
                "file": ".agents/mcp_config.json",
                "servers": null,
                "identity": ["File: .agents/mcp_config.json (Pandra could not list its servers)"],
            })],
        },
        ScanRow {
            label: "an mcp file without servers gives no warning",
            setup: |f| {
                write(
                    &f.project(),
                    ".agents/mcp_config.json",
                    r#"{"mcpServers": {}}"#,
                );
            },
            code: IssueCode::WorkspaceMcpServers,
            expected: Vec::new(),
        },
        ScanRow {
            // One more server than the 10,000 names a scan keeps.
            label: "an mcp file's servers count toward the names bound",
            setup: |f| {
                let servers: Vec<String> =
                    (0..10_001).map(|n| format!(r#""s{n}": {{}}"#)).collect();
                write(
                    &f.project(),
                    ".agents/mcp_config.json",
                    &format!(r#"{{"mcpServers": {{{}}}}}"#, servers.join(",")),
                );
            },
            code: IssueCode::WorkspaceScanIncomplete,
            expected: vec![json!({"reason": "it stopped after 10000 names"})],
        },
    ];
    assert_scan_rows(&rows).await;
}

#[tokio::test]
async fn workspace_scan_limit_and_boundary_warnings() {
    let rows = [
        ScanRow {
            // Without a value for `{user}`, the personal folder is not read and the scan says so.
            label: "a personal folder without its user is not read",
            setup: |f| {
                let project = f.project();
                write(
                    &project,
                    ".gemini/config.json",
                    r#"{"personal_customization_dir": "people/{user}"}"#,
                );
                write(
                    &project,
                    "people/ada/.agents/mcp_config.json",
                    r#"{"mcpServers": {"notes": {}}}"#,
                );
            },
            code: IssueCode::WorkspaceScanIncomplete,
            expected: vec![
                json!({"reason": "personal_customization_dir names {user}, and USER has no value"}),
            ],
        },
        ScanRow {
            // A link out of the repository is not followed: its servers are not read.
            label: "a folder linked out of the repository is not read",
            setup: |f| {
                write(
                    f.temp.path(),
                    "outside/mcp_config.json",
                    r#"{"mcpServers": {"a": {}}}"#,
                );
                symlink(f.temp.path().join("outside"), f.project().join(".agents")).expect("link");
            },
            code: IssueCode::WorkspaceMcpServers,
            expected: Vec::new(),
        },
        ScanRow {
            // 1,001 entries over two folders pass the 1,000 a scan lists.
            label: "entries over two folders share the bound",
            setup: |f| {
                let project = f.project();
                for (folder, count) in [(".agents/skills", 500), ("_agents/skills", 501)] {
                    for n in 0..count {
                        fs::create_dir_all(project.join(folder).join(format!("s{n}")))
                            .expect("a folder");
                    }
                }
            },
            code: IssueCode::WorkspaceScanIncomplete,
            expected: vec![json!({"reason": "it stopped after 1000 directory entries"})],
        },
        ScanRow {
            // A manifest that inherits itself stops at the depth `agy` reads.
            label: "an inherits loop stops at its depth",
            setup: |f| {
                write(
                    &f.project(),
                    ".agents/rules.json",
                    r#"{"inherits": [{"path": ".agents/rules.json"}]}"#,
                );
            },
            code: IssueCode::WorkspaceScanIncomplete,
            expected: vec![json!({"reason": "a manifest inherits more than 4 deep"})],
        },
    ];
    assert_scan_rows(&rows).await;
}

#[tokio::test]
async fn the_personal_folder_takes_the_user_the_run_configures() {
    let f = RunFixture::builder()
        .program("agy")
        .config_file("[defaults.env]\nUSER = \"ada\"\n")
        .vars(&[("USER", "host-user")])
        .build()
        .await;
    let project = f.project();
    write(
        &project,
        ".gemini/config.json",
        r#"{"personal_customization_dir": "people/{user}"}"#,
    );
    write(
        &project,
        "people/ada/.agents/mcp_config.json",
        r#"{"mcpServers": {"notes": {}}}"#,
    );
    write(
        &project,
        "people/host-user/.agents/mcp_config.json",
        r#"{"mcpServers": {"other": {}}}"#,
    );

    assert_eq!(
        warned(&f, IssueCode::WorkspaceMcpServers).await,
        [json!({
            "file": "people/ada/.agents/mcp_config.json",
            "servers": ["notes"],
            "identity": ["File: people/ada/.agents/mcp_config.json (servers: notes)"],
        })]
    );
}

/// A personal folder named by an absolute path is read where it points, beside the workspace's
/// own file, both in the plan, which starts no harness, and at the run's launch.
#[tokio::test]
async fn an_absolute_personal_folder_warns_in_the_plan_and_the_run() {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer(ANSWER))
        .build()
        .await;
    let project = f.project();
    let personal = f.temp.path().join("personal");
    write(
        &project,
        ".gemini/config.json",
        &json!({"personal_customization_dir": personal}).to_string(),
    );
    write(
        &personal,
        ".agents/mcp_config.json",
        r#"{"mcpServers": {"notes": {}}}"#,
    );
    write(
        &project,
        ".agents/mcp_config.json",
        r#"{"mcpServers": {"db": {}}}"#,
    );
    let identities = |details: Vec<Value>| -> Vec<Value> {
        details
            .iter()
            .map(|details| details["identity"].clone())
            .collect()
    };

    let planned = identities(warned(&f, IssueCode::WorkspaceMcpServers).await);
    // Every start of the fake the plan made, the version probe included.
    let planned_starts: Vec<Vec<String>> = (f.harness().invocations().into_iter())
        .map(|invocation| invocation.argv)
        .collect();
    let outcome = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(project),
            ..request()
        })
        .await;

    let expected = [
        json!(["File: .agents/mcp_config.json (servers: db)"]),
        json!([format!(
            "File: {} (servers: notes)",
            personal.join(".agents/mcp_config.json").display()
        )]),
    ];
    assert_eq!(planned, expected, "the plan");
    assert_eq!(
        planned_starts,
        Vec::<Vec<String>>::new(),
        "the plan starts no harness"
    );
    f.assert_ok(&outcome);
    let launched = (f.warnings().into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
        .filter_map(|warning| warning.details)
        .collect();
    assert_eq!(identities(launched), expected, "the run");
}

/// A fixture of `agy` answering, with `USER` configured as `ada`, the test guest, and a project
/// whose personal folder is `people/{user}`, where `ada` has the server `notes` and `bea` `mail`.
async fn personal_folders(guest: &TempDir) -> RunFixture {
    let f = RunFixture::builder()
        .program("agy")
        .scenario(&Scenario::agy_answer("Done."))
        .config_file("[defaults.env]\nUSER = \"ada\"\n")
        .options(with_guest(guest.path(), ContextOptions::default()))
        .build()
        .await;
    let project = f.project();
    write(
        &project,
        ".gemini/config.json",
        r#"{"personal_customization_dir": "people/{user}"}"#,
    );
    for (user, server) in [("ada", "notes"), ("bea", "mail")] {
        write(
            &project,
            &format!("people/{user}/.agents/mcp_config.json"),
            &format!(r#"{{"mcpServers": {{"{server}": {{}}}}}}"#),
        );
    }
    f
}

/// The options of a VM run with `--env USER=bea`.
fn user_bea() -> RunOptions {
    RunOptions {
        backend: Some(Backend::Vm),
        vm: pandra_ops::VmOptions {
            env: vec![EnvFlag {
                name: "USER".parse().expect("a name"),
                value: Some("bea".to_owned()),
            }],
            ..pandra_ops::VmOptions::default()
        },
        ..RunOptions::default()
    }
}

/// The warning of `bea`'s personal folder.
fn bea_warned() -> [Value; 1] {
    [json!({
        "file": "people/bea/.agents/mcp_config.json",
        "servers": ["mail"],
        "identity": ["File: people/bea/.agents/mcp_config.json (servers: mail)"],
    })]
}

#[tokio::test]
async fn the_personal_folder_takes_the_user_a_vm_run_passes() {
    let guest = TempDir::new();
    let f = personal_folders(&guest).await;
    let request = RunRequest {
        options: user_bea(),
        ..request()
    };

    assert_eq!(
        warned_in(&f, IssueCode::WorkspaceMcpServers, request).await,
        bea_warned()
    );
}

#[tokio::test]
async fn the_personal_folder_takes_the_user_a_vm_resume_passes() {
    let guest = TempDir::new();
    let f = personal_folders(&guest).await;
    let created = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(f.project()),
            ..request()
        })
        .await;
    f.assert_ok(&created);
    let id = created.result.session_id.expect("a session");
    let sessions = f.sessions();
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&id).expect("tried") else {
        panic!("the session is free");
    };
    let mut record = f.record(&id);
    record.vm = Some(SessionVm {
        disk: "0123456789abcdef0123456789abcdef"
            .parse::<DiskId>()
            .expect("a disk ID"),
        image: "registry.test/acme/base:1".to_owned(),
        image_digest: Digest::sha256(b"image"),
        image_env: Vec::new(),
    });
    sessions.update(&lock, &record).expect("rewritten");
    drop(lock);
    let resume = ResumeRequest {
        session: SessionChoice::Named(id.to_string()),
        prompt: ResumePrompt::Text("Again?".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: user_bea(),
    };

    let document = dry_run_resume(&f.context(&[]), resume)
        .await
        .expect("a plan");

    let warned: Vec<Value> = (document.warnings.into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
        .filter_map(|warning| warning.details)
        .collect();
    assert_eq!(warned, bea_warned());
}

/// A repository `R` beside the project, with Git on the fixture's `PATH`, holding `files` in one
/// commit; its folder `a` is the workspace of [`in_repo`].
fn repository(f: &RunFixture, files: &[(&str, &str)]) -> PathBuf {
    link_git(&f.bin());
    let repo = GitFixture::init(&f.temp.path().join("R"));
    for (path, contents) in files {
        repo.write(path, contents.as_bytes());
    }
    repo.commit_all("files");
    repo.path().to_path_buf()
}

/// A run in the folder `a` of `repo`.
fn in_repo(repo: &Path) -> RunRequest {
    RunRequest {
        workspace: WorkspaceChoice::Directory(repo.join("a")),
        ..request()
    }
}

/// The servers a warning names, with the file it names.
fn servers_of(warnings: Vec<Value>) -> Vec<(String, Value)> {
    (warnings.into_iter())
        .map(|details| {
            (
                details["file"].as_str().unwrap_or_default().to_owned(),
                details["servers"].clone(),
            )
        })
        .collect()
}

/// The `.agents` folder of the workspace and the `_agent` folder of the repository's root each
/// warn, every folder from the root down to the workspace being read.
#[tokio::test]
async fn each_folder_from_the_root_to_the_workspace_warns() {
    let f = RunFixture::builder().program("agy").build().await;
    let repo = repository(
        &f,
        &[
            ("_agent/mcp_config.json", r#"{"mcpServers": {"root": {}}}"#),
            (
                "a/.agents/mcp_config.json",
                r#"{"mcpServers": {"db": {}, "search": {}}}"#,
            ),
        ],
    );

    let document = dry_run(&f.context(&[]), in_repo(&repo))
        .await
        .expect("a plan");

    let warned: Vec<Value> = (document.warnings.into_iter())
        .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
        .filter_map(|warning| warning.details)
        .collect();
    assert_eq!(
        servers_of(warned),
        [
            ("_agent/mcp_config.json".to_owned(), json!(["root"])),
            (
                "a/.agents/mcp_config.json".to_owned(),
                json!(["db", "search"])
            ),
        ]
    );
}

/// A row's name, the file's path and contents, and the servers its warnings name.
type FileRow<'a> = (&'a str, &'a str, &'a str, Vec<(String, Value)>);

/// A file `agy` may hold servers in that Pandra cannot read warns with no servers, and the files
/// `agy` does not read give nothing.
#[tokio::test]
async fn files_the_scan_cannot_read_or_agy_does_not_read() {
    let over = format!(r#"{{"mcpServers": {{"a": {{}}}}}}{}"#, " ".repeat(1 << 20));
    let rows: [FileRow<'_>; 4] = [
        (
            "over 1 MiB",
            ".agents/mcp_config.json",
            &over,
            vec![(".agents/mcp_config.json".to_owned(), Value::Null)],
        ),
        (
            "not JSON",
            ".agents/mcp_config.json",
            "{mcpServers",
            vec![(".agents/mcp_config.json".to_owned(), Value::Null)],
        ),
        (
            "Claude Code's file",
            ".mcp.json",
            r#"{"mcpServers": {"a": {}}}"#,
            Vec::new(),
        ),
        (
            "Gemini CLI's file",
            ".gemini/settings.json",
            r#"{"mcpServers": {"a": {}}}"#,
            Vec::new(),
        ),
    ];
    for (row, path, contents, expected) in rows {
        let f = RunFixture::builder().program("agy").build().await;
        write(&f.project(), path, contents);

        assert_eq!(
            servers_of(warned(&f, IssueCode::WorkspaceMcpServers).await),
            expected,
            "{row}"
        );
    }
}

/// A folder the harness's arguments add is scanned, in either form of `--add-dir`.
#[tokio::test]
async fn a_folder_agy_s_arguments_add_is_scanned() {
    let f = RunFixture::builder().program("agy").build().await;
    let extra = f.temp.path().join("extra");
    write(
        &extra,
        ".agents/mcp_config.json",
        r#"{"mcpServers": {"x": {}}}"#,
    );
    let file = extra.join(".agents/mcp_config.json").display().to_string();
    let rows: [(&str, Vec<String>); 2] = [
        ("joined", vec![format!("--add-dir={}", extra.display())]),
        (
            "apart",
            vec!["--add-dir".to_owned(), extra.display().to_string()],
        ),
    ];
    for (row, args) in rows {
        let request = RunRequest {
            options: RunOptions {
                harness_args: args.into_iter().map(Into::into).collect(),
                ..request().options
            },
            ..request()
        };

        assert_eq!(
            servers_of(warned_in(&f, IssueCode::WorkspaceMcpServers, request).await),
            [(file.clone(), json!(["x"]))],
            "{row}"
        );
    }
}

/// A generated workspace holds nothing of the current directory, while a folder the arguments add
/// is still scanned.
#[tokio::test]
async fn a_generated_workspace_scans_only_what_the_arguments_add() {
    let f = RunFixture::builder().program("agy").build().await;
    write(
        &f.project(),
        ".agents/mcp_config.json",
        r#"{"mcpServers": {"a": {}}}"#,
    );
    let extra = f.temp.path().join("extra");
    write(
        &extra,
        ".agents/mcp_config.json",
        r#"{"mcpServers": {"x": {}}}"#,
    );
    let request = |args: Vec<String>| RunRequest {
        workspace: WorkspaceChoice::Generated,
        options: RunOptions {
            harness_args: args.into_iter().map(Into::into).collect(),
            ..request().options
        },
        ..request()
    };
    let cx = f.context_in(f.project(), &[]);
    let warned_of = async |request: RunRequest| {
        let document = dry_run(&cx, request).await.expect("a plan");
        servers_of(
            (document.warnings.into_iter())
                .filter(|warning| warning.code == IssueCode::WorkspaceMcpServers)
                .filter_map(|warning| warning.details)
                .collect(),
        )
    };

    assert_eq!(
        warned_of(request(Vec::new())).await,
        Vec::<(String, Value)>::new()
    );
    assert_eq!(
        warned_of(request(vec![
            "--add-dir".to_owned(),
            extra.display().to_string()
        ]))
        .await,
        [(
            extra.join(".agents/mcp_config.json").display().to_string(),
            json!(["x"])
        )]
    );
}

/// On macOS, whose file system ignores case, a file `agy` opens by name is found in any case, and
/// one whose name differs by a code point the file system keeps, such as a soft hyphen, is not.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_file_is_found_on_macos_as_its_file_system_finds_it() {
    let rows = [
        (
            "another case",
            ".Agents/MCP_Config.json",
            vec![json!(["a"])],
        ),
        ("a soft hyphen", ".agents/mcp_c\u{AD}onfig.json", vec![]),
    ];
    for (case, path, expected) in rows {
        let f = RunFixture::builder().program("agy").build().await;
        write(&f.project(), path, r#"{"mcpServers": {"a": {}}}"#);

        let servers: Vec<Value> = (warned(&f, IssueCode::WorkspaceMcpServers).await.into_iter())
            .map(|details| details["servers"].clone())
            .collect();

        assert_eq!(servers, expected, "{case}");
    }
}
