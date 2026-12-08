//! The permission modes a Pi run asks for: the refusal of `auto`, and the modes Pi has.

use super::*;

/// Pi has no `auto`: a run, a resume, and a dry run in it end with the command in each mode Pi
/// has, `read-only` first and only `bypass` left to the user, after every other problem's steps.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one refusal through each entry point"
)]
async fn auto_is_refused_before_anything_starts() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let definition = f.project().join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str("\n[env.NEEDED]\nrequired = true\n");
    fs::write(&definition, text).expect("write pandra.toml");
    f.configure("[defaults.env]\nNEEDED = \"x\"\n");
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let id = created.result.session_id.expect("a session");
    let auto = || RunRequest {
        options: pandra_ops::RunOptions::default(),
        ..request("Review it.")
    };
    // The last two steps, each with whether only the user takes it.
    let last_two = |steps: &[pandra_protocol::RemediationStep]| -> Vec<(String, bool)> {
        steps[steps.len().saturating_sub(2)..]
            .iter()
            .map(|step| (step.command.clone().unwrap_or_default(), step.needs_user))
            .collect()
    };
    let ends = |command: &str, tail: &str| command.ends_with(tail);

    f.configure("");
    let outcome = f.run(auto()).await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        codes,
        [IssueCode::PermissionModeUnavailable, IssueCode::EnvMissing]
    );
    let issue = &error.issues[0];
    assert_eq!(
        issue.message,
        "pi has no permission mode auto; it runs in bypass or read-only"
    );
    assert_eq!(
        issue.details,
        Some(json!({"harness": "pi", "permission_mode": "auto", "modes": ["bypass", "read-only"]}))
    );
    let tail = &error.remediation[error.remediation.len() - 2..];
    let read_only = "--harness pi --permission-mode read-only --headless --prompt 'Review it.'";
    let bypass = "--harness pi --permission-mode bypass --headless --prompt 'Review it.'";
    let shown: Vec<(&str, bool, &str)> = tail
        .iter()
        .map(|step| {
            (
                step.command.as_deref().unwrap_or_default(),
                step.needs_user,
                step.description.as_str(),
            )
        })
        .collect();
    assert!(ends(shown[0].0, read_only), "{shown:?}");
    assert!(ends(shown[1].0, bypass), "{shown:?}");
    assert_eq!(
        shown
            .iter()
            .map(|(_, needs_user, description)| (*needs_user, *description))
            .collect::<Vec<_>>(),
        [
            (false, "run on pi in read-only"),
            (true, "run on pi with its permission checks skipped"),
        ]
    );
    assert!(
        error.remediation[..error.remediation.len() - 2]
            .iter()
            .all(|step| !step
                .command
                .as_deref()
                .unwrap_or_default()
                .contains("--permission-mode")),
        "the variable's steps come first: {:?}",
        error.remediation
    );
    assert!(
        error.remediation.len() > 2,
        "the variable has steps of its own: {:?}",
        error.remediation
    );

    f.configure("[defaults.env]\nNEEDED = \"x\"\n");
    let resumed = resume_again(&f, &created, None).await;
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );

    assert_ne!(resumed.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PermissionModeUnavailable], "{error:?}");
    assert_eq!(
        last_two(&error.remediation),
        [
            (
                format!(
                    "{pandra} resume {id} --permission-mode read-only --headless --prompt 'Again?'"
                ),
                false
            ),
            (
                format!(
                    "{pandra} resume {id} --permission-mode bypass --headless --prompt 'Again?'"
                ),
                true
            ),
        ]
    );
    assert_eq!(f.conversations().len(), 1, "nothing more launched");

    f.configure("");
    let dry_steps = |document: &pandra_protocol::DryRunDocument| -> Vec<(IssueCode, Vec<String>)> {
        document
            .problems
            .iter()
            .map(|problem| {
                (
                    problem.issue.code,
                    problem
                        .remediation
                        .iter()
                        .map(|step| step.command.clone().unwrap_or_default())
                        .collect(),
                )
            })
            .collect()
    };
    let planned = dry_run(&f.context(&[]), auto()).await.expect("a plan");
    let problems = dry_steps(&planned);
    let codes: Vec<IssueCode> = problems.iter().map(|(code, _)| *code).collect();
    assert_eq!(
        codes,
        [IssueCode::EnvMissing, IssueCode::PermissionModeUnavailable]
    );
    let [first, second] = problems[1].1.as_slice() else {
        panic!("two alternatives: {problems:?}")
    };
    assert!(
        first.contains("--dry-run") && ends(first, read_only),
        "{first}"
    );
    assert!(
        second.contains("--dry-run") && ends(second, bypass),
        "{second}"
    );
    let all: Vec<&String> = problems.iter().flat_map(|(_, steps)| steps).collect();
    assert_eq!(
        all.iter()
            .filter(|command| ends(command, read_only))
            .count(),
        1,
        "{all:?}"
    );

    let inside = f.data_dir().join("inside");
    fs::create_dir_all(&inside).expect("create a directory in the data directory");
    let planned = dry_run(
        &f.context(&[]),
        RunRequest {
            workspace: WorkspaceChoice::Directory(inside),
            ..auto()
        },
    )
    .await
    .expect("a plan");
    let problems = dry_steps(&planned);
    let (last, steps) = problems.last().expect("problems");
    assert_eq!(*last, IssueCode::PermissionModeUnavailable, "{problems:?}");
    assert!(
        steps
            .iter()
            .all(|command| command.contains("--workspace new")),
        "{steps:?}"
    );
    assert!(
        problems
            .iter()
            .any(|(code, steps)| *code == IssueCode::WorkspaceInsideDataDir && steps.is_empty()),
        "{problems:?}"
    );

    let planned = dry_run(
        &f.context(&[]),
        RunRequest {
            options: pandra_ops::RunOptions {
                harness_args: vec!["--thinking".into(), "high".into()],
                ..pandra_ops::RunOptions::default()
            },
            ..auto()
        },
    )
    .await
    .expect("a plan");
    let problems = dry_steps(&planned);
    let (_, overlap) = problems
        .iter()
        .find(|(code, _)| *code == IssueCode::HarnessArgsOverlap)
        .expect("the overlap");
    assert!(
        overlap.iter().any(
            |command| command.contains("--harness pi --permission-mode read-only")
                && command.ends_with("--effort LEVEL")
        ),
        "{overlap:?}"
    );
    f.configure("[defaults.env]\nNEEDED = \"x\"\n");
    fs::remove_file(f.temp.path().join("bin/pi")).expect("uninstall Pi");
    let server = FakeReleaseServer::start("1.5.2", Vec::new());
    // The picker's rows: claude-code, codex, and pi.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![2])],
        Vec::new(),
    ));
    let outcome = f
        .run_in(&terminal(&f, prompter, Some(&server)), {
            let mut request = request("Review it.");
            request.harness = None;
            request.options.permission = None;
            request
        })
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PermissionModeUnavailable], "{error:?}");
    let shown = last_two(&error.remediation);
    assert!(
        ends(&shown[0].0, read_only) && ends(&shown[1].0, bypass),
        "{shown:?}"
    );
    assert_eq!(
        server.requests(),
        Vec::<String>::new(),
        "nothing downloaded"
    );
}

/// A run refused for Pi's missing `auto` plans no harness, yet its harness arguments are checked
/// against Pi's owned flags, so the alternatives leave out an owned flag that would refuse them
/// again, in a run and in a resume.
#[tokio::test]
async fn owned_arguments_are_refused_beside_the_missing_mode() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let id = created.result.session_id.expect("a session");
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );
    let options = || pandra_ops::RunOptions {
        harness_args: vec!["--thinking".into(), "high".into()],
        ..pandra_ops::RunOptions::default()
    };
    let steps = |error: &pandra_protocol::ErrorObject| -> Vec<String> {
        error
            .remediation
            .iter()
            .map(|step| step.command.clone().unwrap_or_default())
            .collect()
    };

    let outcome = f
        .run(RunRequest {
            options: options(),
            ..request("Review it.")
        })
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        codes,
        [
            IssueCode::PermissionModeUnavailable,
            IssueCode::HarnessArgsOverlap
        ]
    );
    let run = format!("{pandra} run . --workspace new --harness pi");
    assert_eq!(
        steps(&error),
        [
            format!(
                "{run} --permission-mode read-only --headless --prompt 'Review it.' --effort LEVEL"
            ),
            format!("{run} --permission-mode read-only --headless --prompt 'Review it.'"),
            format!("{run} --permission-mode bypass --headless --prompt 'Review it.'"),
        ]
    );

    let resumed = f
        .resume(ResumeRequest {
            session: SessionChoice::Named(id.to_string()),
            prompt: ResumePrompt::Text("Again?".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: options(),
        })
        .await;

    assert_ne!(resumed.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        codes,
        [
            IssueCode::PermissionModeUnavailable,
            IssueCode::HarnessArgsOverlap
        ]
    );
    let resume = format!("{pandra} resume {id}");
    assert_eq!(
        steps(&error),
        [
            format!(
                "{resume} --permission-mode read-only --headless --prompt 'Again?' --effort LEVEL"
            ),
            format!("{resume} --permission-mode read-only --headless --prompt 'Again?'"),
            format!("{resume} --permission-mode bypass --headless --prompt 'Again?'"),
        ]
    );
}

/// A run on Pi in a mode it lacks steps to the session that has its name, and to the session
/// that owns its workspace, in `read-only`, the mode its other steps run in, never in the mode
/// it was refused.
#[tokio::test]
async fn another_session_s_step_runs_in_the_mode_pi_has() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let name = pandra_protocol::SessionName::try_new("taken").expect("a name");
    let created = f
        .run(RunRequest {
            name: Some(name.clone()),
            ..request("Review it.")
        })
        .await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let id = created.result.session_id.expect("a session");
    let workspace = PathBuf::from(&f.record(&id).workspace.path);
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );
    let resume = format!("{pandra} resume taken --permission-mode read-only --prompt ...");

    let outcome = f
        .run(RunRequest {
            name: Some(name),
            workspace: WorkspaceChoice::Directory(workspace),
            options: pandra_ops::RunOptions {
                permission: Some(PermissionMode::Auto),
                ..pandra_ops::RunOptions::default()
            },
            ..request("Review it.")
        })
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        codes,
        [
            IssueCode::PermissionModeUnavailable,
            IssueCode::SessionNameTaken,
            IssueCode::WorkspaceInsideDataDir
        ]
    );
    let steps: Vec<String> = error
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect();
    let remove = format!("{pandra} session remove taken");
    assert_eq!(steps[..3], [resume.clone(), remove, resume], "{steps:?}");
}

/// A run on another harness whose name a Pi session has steps to resuming that session in the
/// mode the resume takes when Pi has it and the session's home allows it, else in the first mode
/// that does, the user's step when it runs in `bypass`; each step resumes the session as printed.
#[tokio::test]
async fn a_step_to_a_pi_session_takes_a_mode_its_resume_allows() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let name = pandra_protocol::SessionName::try_new("taken").expect("a name");
    let created = f
        .run(RunRequest {
            name: Some(name.clone()),
            ..request("Review it.")
        })
        .await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    let home = PathBuf::from(&start.env["PI_CODING_AGENT_DIR"]);
    f.play(&Scenario::pi_resumed("Again."));
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );
    // The step the run on Claude Code, without `--permission-mode`, gives for the name.
    let step = || async {
        f.run(RunRequest {
            name: Some(name.clone()),
            harness: Some(HarnessKind::ClaudeCode),
            options: pandra_ops::RunOptions::default(),
            ..request("Review it.")
        })
        .await;
        let error = f.errors().pop().expect("an error");
        error
            .remediation
            .iter()
            .find(|step| {
                step.command
                    .as_deref()
                    .is_some_and(|command| command.contains(" resume taken "))
            })
            .map(|step| (step.command.clone().unwrap_or_default(), step.needs_user))
            .expect("a step that resumes the session")
    };
    // Each row: the configuration, whether the home holds an extension from then on, the option
    // the step prints, the mode its resume runs in, and whether the step is the user's.
    let rows = [
        (
            "auto by default",
            "",
            false,
            "--permission-mode read-only ",
            Some(PermissionMode::ReadOnly),
            false,
        ),
        (
            "bypass from the configuration",
            "[harnesses.pi]\npermission-mode = \"bypass\"\n",
            false,
            "",
            None,
            true,
        ),
        (
            "an extension in the home",
            "",
            true,
            "--permission-mode bypass ",
            Some(PermissionMode::Bypass),
            true,
        ),
        (
            "read-only from the configuration beside an extension",
            "[harnesses.pi]\npermission-mode = \"read-only\"\n",
            true,
            "--permission-mode bypass ",
            Some(PermissionMode::Bypass),
            true,
        ),
    ];
    for (row, config, extension, option, permission, needs_user) in rows {
        if extension {
            fs::create_dir_all(home.join("extensions/tools")).expect("create an extension");
        }
        f.configure(config);
        assert_eq!(
            step().await,
            (
                format!("{pandra} resume taken {option}--prompt ..."),
                needs_user
            ),
            "{row}"
        );
        let resumed = resume_again(&f, &created, permission).await;
        assert_eq!(
            resumed.result.outcome,
            Outcome::Completed,
            "{row}: {:?}",
            f.errors()
        );
    }
}

#[tokio::test]
async fn a_harness_permission_starts_pi_without_the_flag() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    // `read-only` runs too, with only the tools that read; resumes share the launch.
    for (mode, tools) in [("bypass", None), ("read-only", Some("read,grep,find,ls"))] {
        f.configure(&format!("[harnesses.pi]\npermission-mode = \"{mode}\"\n"));
        let mut request = request("Review it.");
        request.options.permission = None;
        let outcome = f.run(request).await;

        let errors = f.errors();
        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{mode}: {errors:?}"
        );
        let start = f.conversations().pop().expect("a conversation");
        assert_eq!(after(&start.argv, "--tools"), tools, "{mode}");
    }
}

/// An extension in the session's home refuses a `read-only` resume before Pi starts; Pi has no
/// `auto` to offer instead, and a resume in `auto` offers only `bypass`.
#[tokio::test]
async fn an_extension_in_the_home_refuses_read_only() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let created = f.run(request("Review it.")).await;
    assert_eq!(
        created.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    let home = PathBuf::from(&start.env["PI_CODING_AGENT_DIR"]);
    let extension = home.join("extensions/tools.ts");
    fs::create_dir_all(home.join("extensions")).expect("create extensions/");
    fs::write(&extension, "export default function () {}\n").expect("write the extension");

    f.configure("[harnesses.pi]\npermission-mode = \"read-only\"\n");

    let resumed = resume_again(&f, &created, None).await;

    assert_ne!(resumed.result.outcome, Outcome::Completed);
    let error = f.errors().pop().expect("an error");
    assert_eq!(
        (error.code, error.message),
        (
            ErrorCode::PermissionModeUnavailable,
            format!(
                "{} would let the harness act beyond read-only; remove it",
                extension.display()
            )
        )
    );

    f.configure("");
    resume_again(&f, &created, None).await;

    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    let steps: Vec<(String, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.clone().unwrap_or_default(), step.needs_user))
        .collect();
    assert_eq!(
        steps,
        [(
            format!(
                "pandra --config-file {} resume {} --permission-mode bypass --headless --prompt 'Again?'",
                f.temp.path().join("config.toml").display(),
                created.result.session_id.expect("a session")
            ),
            true
        )]
    );

    // A home whose `extensions` cannot be listed leaves `read-only` out too, and says why beside
    // the missing mode.
    fs::remove_file(&extension).expect("remove the extension");
    fs::remove_dir(home.join("extensions")).expect("remove extensions/");
    fs::write(home.join("extensions"), "").expect("write a file in its place");
    resume_again(&f, &created, None).await;

    let error = f.errors().pop().expect("an error");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(
        codes,
        [IssueCode::PermissionModeUnavailable, IssueCode::IoError],
        "{error:?}"
    );
    let steps: Vec<bool> = error
        .remediation
        .iter()
        .map(|step| step.needs_user)
        .collect();
    assert_eq!(steps, [true], "only the bypass step: {error:?}");
    assert_eq!(f.conversations().len(), 1, "Pi is not started again");
}
