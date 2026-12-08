//! The command a failed preflight pins: it keeps the harness version and repeats the run or resume
//! as it was asked.

use std::fs;
use std::path::PathBuf;

use pandra_ops::session::{ResumePrompt, resume_in};
use pandra_ops::{
    BuildOutput, BuildRequest, ContextOptions, LockfileMode, OutputSchemaSource, PromptChoice,
    RemoveOnExit, RunRequest, WorkspaceChoice, build, dry_run, run_in, run_tui_in,
};
use pandra_protocol::{
    ErrorCode, InteractionMode, IssueCode, LocalName, PermissionMode, SessionName,
};

use super::{Fixture, request, resume_request, scenario};

#[tokio::test]
async fn the_pinned_command_keeps_the_harness_version() {
    let f = Fixture::new().await;
    f.config("[harnesses]\ndownloads = \"manual\"\n");
    // A schema that is not there, which the pinned command leaves out.
    let request = {
        let mut request = request();
        request.output_schema = Some(OutputSchemaSource::File("missing.json".into()));
        request.options.harness_version = Some("2.1.311".parse().expect("a release"));
        request
    };
    let outcome = run_in(&f.cx(ContextOptions::default()), request, f.temp.path()).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let last = error.remediation.last().expect("the pinned command");
    assert!(
        last.command
            .as_deref()
            .unwrap_or_default()
            .contains("--harness-version 2.1.311")
            && !last
                .command
                .as_deref()
                .unwrap_or_default()
                .contains("--output-schema"),
        "{:?}",
        last.command
    );
}

/// The run or resume pinned at the end of a failed preflight repeats the invocation's options
/// that still apply, with the prompt text or `...` for a long one, and leaves out what the checks
/// refused: here a name another session holds, and the harness arguments that repeat an owned
/// flag, with its value, while the other harness arguments stay. A run the checks refused no
/// option of gets no such step, since running it unchanged is what the user does once the other
/// steps are done.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of invocations and their pinned steps"
)]
async fn the_pinned_command_repeats_the_invocation() {
    let f = Fixture::new().await;
    let _harness = f.on_path(&scenario("2.1.300"));
    let project = f.temp.path().join("reviewer");
    let definition = project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str("\n[env.NEEDED]\nrequired = true\n");
    fs::write(&definition, &text).expect("write pandra.toml");
    let store = |dir: PathBuf, name: &str| {
        let cx = f.cx_in(dir, ContextOptions::default());
        let name = LocalName::try_new(name).expect("a name");
        async move {
            let built = build(
                &cx,
                BuildRequest {
                    project: None,
                    output: BuildOutput::Store { name: Some(name) },
                    lockfile: LockfileMode::Frozen,
                },
            )
            .await
            .expect("build");
            built.package.package_digest.hex()
        }
    };
    // Another directory, so the build of `reviewer` below keeps this name.
    let bare = store(f.copy_project("bare"), "bare").await;
    text.push_str("\n[prompt]\ntext = \"Review.\\n\"\n");
    fs::write(&definition, &text).expect("write pandra.toml");
    let digest = store(project.clone(), "reviewer").await;
    // A session named n1, made while the variable has a value.
    f.config("[defaults.env]\nNEEDED = \"x\"\n");
    let named = run_in(
        &f.cx(ContextOptions::default()),
        RunRequest {
            reference: "reviewer".to_owned(),
            name: Some(SessionName::try_new("n1").expect("a name")),
            workspace: WorkspaceChoice::Directory(".".into()),
            ..request()
        },
        f.temp.path(),
    )
    .await;
    assert_eq!(named.exit_code(), 0, "{:?}", f.last_error());
    let session = named.result.session_id.expect("a session");
    f.config("");
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );
    let stored = || RunRequest {
        reference: "reviewer".to_owned(),
        prompt: PromptChoice::Package,
        workspace: WorkspaceChoice::Directory(".".into()),
        ..request()
    };
    let text = |text: &str| PromptChoice::Text(text.to_owned());
    let n1 = || Some(SessionName::try_new("n1").expect("a name"));
    let rows: Vec<(&str, RunRequest, Option<String>)> = vec![
        (
            "no prompt options",
            RunRequest {
                name: n1(),
                ..stored()
            },
            Some(format!("{pandra} run reviewer@sha256:{digest} --headless")),
        ),
        (
            "every option that applies",
            RunRequest {
                prompt: text("hi"),
                prompt_append: vec!["a".to_owned(), "b".to_owned()],
                name: n1(),
                remove: RemoveOnExit::Remove,
                options: pandra_ops::RunOptions {
                    permission: Some(PermissionMode::ReadOnly),
                    harness_args: vec!["--add-dir".into(), "/a b".into()],
                    ..stored().options
                },
                ..stored()
            },
            Some(format!(
                "{pandra} run reviewer@sha256:{digest} --rm --permission-mode read-only --headless --prompt hi --prompt-append a --prompt-append b -- --add-dir '/a b'"
            )),
        ),
        (
            "a package without a prompt",
            RunRequest {
                reference: "bare".to_owned(),
                name: n1(),
                ..stored()
            },
            Some(format!(
                "{pandra} run bare@sha256:{bare} --headless --prompt ..."
            )),
        ),
        (
            "standard input",
            RunRequest {
                prompt: PromptChoice::Stdin(b"hi".to_vec()),
                name: n1(),
                ..stored()
            },
            Some(format!(
                "{pandra} run reviewer@sha256:{digest} --headless --prompt -"
            )),
        ),
        (
            "nothing the checks refused",
            RunRequest {
                prompt: text("hi"),
                ..stored()
            },
            None,
        ),
        (
            "overlapping harness arguments",
            RunRequest {
                prompt: text("hi"),
                options: pandra_ops::RunOptions {
                    harness_args: vec![
                        "--model".into(),
                        "x".into(),
                        "--add-dir".into(),
                        "/a".into(),
                        "--chrome".into(),
                    ],
                    ..stored().options
                },
                ..stored()
            },
            Some(format!(
                "{pandra} run reviewer@sha256:{digest} --headless --prompt hi -- --add-dir /a"
            )),
        ),
        (
            "quotes and backslashes a shell reads back",
            RunRequest {
                prompt: text("Say \"hi\" \\ there."),
                name: n1(),
                ..stored()
            },
            Some(format!(
                "{pandra} run reviewer@sha256:{digest} --headless --prompt 'Say \"hi\" \\ there.'"
            )),
        ),
        (
            "a long prompt",
            RunRequest {
                prompt: text(&"é".repeat(200)),
                prompt_append: vec!["x".repeat(201)],
                name: n1(),
                ..stored()
            },
            Some(format!(
                "{pandra} run reviewer@sha256:{digest} --headless --prompt '{}' --prompt-append ...",
                "é".repeat(200)
            )),
        ),
        (
            "text a shown command would not read back",
            RunRequest {
                prompt: text("Review it.\nThen fix it."),
                prompt_append: vec!["Be brief.".to_owned()],
                name: n1(),
                ..stored()
            },
            Some(format!(
                "{pandra} run reviewer@sha256:{digest} --headless --prompt ... --prompt-append 'Be brief.'"
            )),
        ),
    ];
    for (name, request, expected) in rows {
        let outcome = run_in(&f.cx(ContextOptions::default()), request, f.temp.path()).await;
        assert_eq!(outcome.exit_code(), 1, "{name}");
        let error = f.last_error();
        let run = error
            .remediation
            .iter()
            .filter_map(|step| step.command.as_deref())
            .rfind(|command| command.starts_with(&format!("{pandra} run ")));
        assert_eq!(run, expected.as_deref(), "{name}");
    }

    // A TUI of a package without a prompt opens idle, so its rerun adds no prompt.
    let outcome = run_tui_in(
        &f.cx(ContextOptions::default()),
        RunRequest {
            reference: "bare".to_owned(),
            interaction: InteractionMode::Tui,
            ..stored()
        },
        f.temp.path(),
    )
    .await;
    assert_eq!(outcome.exit_code, 1, "the TUI");
    assert!(
        f.last_error().remediation.iter().all(|step| !step
            .command
            .as_deref()
            .unwrap_or_default()
            .contains(" run ")),
        "the TUI: running it unchanged is no step"
    );

    let outcome = resume_in(
        &f.cx(ContextOptions::default()),
        {
            let mut request = resume_request(session);
            request.prompt = ResumePrompt::Text("x".to_owned());
            request.options.harness_args = vec!["--add-dir".into(), "/x".into()];
            request
        },
        f.temp.path(),
    )
    .await;
    assert_eq!(outcome.exit_code(), 1, "a resume");
    let error = f.last_error();
    assert!(
        error.remediation.iter().all(|step| !step
            .command
            .as_deref()
            .unwrap_or_default()
            .contains(" resume ")),
        "a resume: resuming it unchanged is no step"
    );
}

/// A digest that two local names hold is refused with one step, the run as it was asked with
/// `AGENT` in the digest's place; the message and `details` name the references.
#[tokio::test]
async fn an_ambiguous_digest_gives_a_run_per_reference() {
    let f = Fixture::new().await;
    let mut digest = String::new();
    // One project in two directories, so the two names share its digest.
    for (dir, name) in [
        (f.temp.path().join("reviewer"), "reviewer"),
        (f.copy_project("rev"), "rev"),
    ] {
        let built = build(
            &f.cx_in(dir, ContextOptions::default()),
            BuildRequest {
                project: None,
                output: BuildOutput::Store {
                    name: Some(LocalName::try_new(name).expect("a name")),
                },
                lockfile: LockfileMode::Frozen,
            },
        )
        .await
        .expect("build");
        digest = built.package.package_digest.hex();
    }

    let outcome = run_in(
        &f.cx(ContextOptions::default()),
        RunRequest {
            reference: format!("sha256:{digest}"),
            prompt: PromptChoice::Text("hi".to_owned()),
            workspace: WorkspaceChoice::Directory(".".into()),
            ..request()
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::AmbiguousDigest);
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );
    let commands: Vec<Option<String>> = error
        .remediation
        .iter()
        .map(|step| step.command.clone())
        .collect();
    assert_eq!(
        commands,
        [Some(format!("{pandra} run AGENT --headless --prompt hi"))]
    );
}

/// A `--harness-version` the adapter does not run is refused with no step: no pin chose it, and
/// a rerun repeats the flag.
#[tokio::test]
async fn a_refused_harness_version_flag_gets_no_step() {
    let f = Fixture::new().await;
    let managed = f.managed("2.1.100", &scenario("2.1.100"));

    let outcome = run_in(
        &f.cx(ContextOptions::default()),
        {
            let mut request = request();
            request.options.harness_version = Some("2.1.100".parse().expect("a release"));
            request
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::HarnessVersionUnsupported]);
    assert_eq!(error.remediation, [], "no step");
    assert!(managed.invocations().is_empty(), "nothing started");

    // With a workspace inside the data directory too, a dry run gives that problem no rerun:
    // the rerun would keep the refused version.
    let inside = f.home().join(".local/share/pandra/inside");
    fs::create_dir_all(&inside).expect("create the directory");
    let document = dry_run(&f.cx(ContextOptions::default()), {
        let mut request = request();
        request.workspace = WorkspaceChoice::Directory(inside);
        request.options.harness_version = Some("2.1.100".parse().expect("a release"));
        request
    })
    .await
    .expect("a plan");
    let problems: Vec<(IssueCode, usize)> = document
        .problems
        .iter()
        .map(|problem| (problem.issue.code, problem.remediation.len()))
        .collect();
    assert_eq!(
        problems,
        [
            (IssueCode::HarnessVersionUnsupported, 0),
            (IssueCode::WorkspaceInsideDataDir, 0)
        ]
    );
}

#[tokio::test]
async fn a_workspace_that_is_a_file_gives_no_rerun() {
    let f = Fixture::new().await;
    f.on_path(&scenario("2.1.311"));
    let file = f.temp.path().join("notes.txt");
    fs::write(&file, "").expect("write the file");
    let outcome = run_in(
        &f.cx(ContextOptions::default()),
        RunRequest {
            workspace: WorkspaceChoice::Directory(file),
            ..request()
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::WorkspaceNotDirectory]);
    // A rerun would name the same file.
    assert_eq!(error.remediation, [], "no step");
}

#[tokio::test]
async fn a_worktree_refused_inside_the_data_directory_reruns_in_a_new_workspace() {
    let f = Fixture::new().await;
    f.on_path(&scenario("2.1.311"));
    // No repository holds a directory of the data directory, which is no place to run in either.
    let inside = f.home().join(".local/share/pandra/inside");
    fs::create_dir_all(&inside).expect("create the directory");
    let reviewer = f.temp.path().join("reviewer").display().to_string();
    let outcome = run_in(
        &f.cx_in(inside, ContextOptions::default()),
        RunRequest {
            reference: reviewer.clone(),
            workspace: WorkspaceChoice::Worktree,
            ..request()
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 1);
    let steps: Vec<(Option<String>, String)> = f
        .last_error()
        .remediation
        .into_iter()
        .map(|step| (step.command, step.description))
        .collect();
    assert_eq!(
        steps,
        [(
            Some(format!(
                "pandra --config-file {} run {reviewer} --workspace new --headless --prompt 'Review the diff.'",
                f.temp.path().join("config.toml").display()
            )),
            "run it in a new generated workspace instead, without a worktree".to_owned()
        )]
    );
}
