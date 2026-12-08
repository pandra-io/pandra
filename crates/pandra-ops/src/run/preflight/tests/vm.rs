//! The VM options and the VM backend in the preflight of a run and a resume.

use super::*;

/// Installs the fake harness as Claude Code and as Codex, so nothing chooses one.
fn two_harnesses(temp: &TempDir) -> PathBuf {
    let bin = harness(temp, "2.1.285 (Claude Code)");
    HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("ok"));
    bin
}

fn vm_options(cpus: Option<u32>, memory: Option<&str>) -> crate::VmOptions {
    crate::VmOptions {
        cpus,
        memory: memory.map(|size| size.parse().expect("a size")),
        ..crate::VmOptions::default()
    }
}

/// The network options a run on the VM backend takes: `--network-preset balanced`, `--allow-host a.test
/// --allow-host b.test:8443`, and `-p 3000`.
fn network_options() -> crate::VmOptions {
    crate::VmOptions {
        network: Some(pandra_protocol::NetworkPreset::Balanced),
        allow_hosts: vec![
            "a.test".parse().expect("a destination"),
            "b.test:8443".parse().expect("a destination"),
        ],
        publish: vec!["3000".parse().expect("a port")],
        ..crate::VmOptions::default()
    }
}

fn network_only() -> crate::VmOptions {
    crate::VmOptions {
        network: network_options().network,
        ..crate::VmOptions::default()
    }
}

fn allow_hosts_only() -> crate::VmOptions {
    crate::VmOptions {
        allow_hosts: network_options().allow_hosts,
        ..crate::VmOptions::default()
    }
}

/// `--env TOKEN=t0k-6d1e --env HOME_DIR`.
fn env_flags() -> Vec<crate::EnvFlag> {
    vec![
        crate::EnvFlag {
            name: "TOKEN".parse().expect("a name"),
            value: Some("t0k-6d1e".to_owned()),
        },
        crate::EnvFlag {
            name: "HOME_DIR".parse().expect("a name"),
            value: None,
        },
    ]
}

fn env_only() -> crate::VmOptions {
    crate::VmOptions {
        env: env_flags(),
        ..crate::VmOptions::default()
    }
}

fn publish_only() -> crate::VmOptions {
    crate::VmOptions {
        publish: network_options().publish,
        ..crate::VmOptions::default()
    }
}

/// A VM option on a run that the host runs is a usage error naming the flag, before a harness
/// that nothing chooses is reported.
#[tokio::test]
async fn host_run_with_a_vm_option() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = two_harnesses(&temp);
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let rows = [
        ("--cpus", vm_options(Some(2), None)),
        ("--memory", vm_options(None, Some("2GiB"))),
        ("--cpus", vm_options(Some(2), Some("2GiB"))),
        ("--network-preset", network_only()),
        ("--allow-host", allow_hosts_only()),
        ("--publish", publish_only()),
        ("--env", env_only()),
        ("--network-preset", network_options()),
    ];
    for (flag, vm) in rows {
        let mut on_the_host = request("./");
        on_the_host.options.vm = vm;
        let error = failure(&cx, &on_the_host).await;
        assert_eq!(
            (error.code, error.message.as_str()),
            (
                ErrorCode::UsageError,
                format!("{flag} needs the vm backend; add --backend vm").as_str()
            ),
            "{flag}"
        );
    }
}

/// A VM option on a host run is refused before the project is built, which takes the project's
/// lock and, with `--lock-update`, can rewrite `pandra.lock`.
#[tokio::test]
async fn a_vm_option_is_refused_before_the_build() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = harness(&temp, "2.1.285 (Claude Code)");
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let mut on_the_host = request("./");
    on_the_host.lockfile = LockfileMode::Update;
    on_the_host.options.vm = vm_options(Some(2), None);

    let error = failure(&cx, &on_the_host).await;

    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        project_locks(&cx),
        Vec::<String>::new(),
        "the build started"
    );
}

/// The project locks under the data directory, which a build takes.
fn project_locks(cx: &Context) -> Vec<String> {
    fs::read_dir(cx.dirs().data_dir().join("locks"))
        .into_iter()
        .flatten()
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("project-"))
        .collect()
}

/// A run on the VM backend on a machine that cannot run a VM is refused before the harness is
/// chosen and the project built, with the one step that runs it on the host, without the VM
/// options, in a run and a dry run alike; another platform can run a VM.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_vm_run_is_refused_first() {
    let temp = TempDir::new();
    project(&temp, "").await;
    let bin = two_harnesses(&temp);
    let cx = context(&temp, Some(&bin), ContextOptions::default(), &[]);
    let inside = cx.dirs().data_dir().join("ws");
    fs::create_dir_all(&inside).expect("create the workspace");
    let mut in_a_vm = request("./");
    in_a_vm.workspace = WorkspaceChoice::Directory(inside.clone());
    in_a_vm.options.backend = Some(Backend::Vm);
    in_a_vm.options.vm = vm_options(Some(2), Some("2GiB"));
    in_a_vm.options.harness_args = vec!["--model".into(), "other".into()];

    let refused = failure(&cx, &in_a_vm).await;
    let dry = crate::dry_run(&cx, in_a_vm)
        .await
        .expect_err("a dry run is refused too")
        .to_error_object();

    let host = |dry_run: &str| {
        format!(
            "pandra run ./ {dry_run}--workspace {} --backend host --headless --prompt 'review it' -- --model other",
            inside.display()
        )
    };
    for (error, step) in [(&refused, host("")), (&dry, host("--dry-run "))] {
        assert_eq!(
            (error.code, codes(error), commands(error)),
            (
                ErrorCode::PreflightFailed,
                vec![IssueCode::BackendUnsupported],
                vec![step.as_str()]
            )
        );
    }
    assert_eq!(
        project_locks(&cx),
        Vec::<String>::new(),
        "the build started"
    );
}

/// A step that repeats a run repeats its backend and its VM options, so it never moves a VM run
/// to the host, and names each `--env` without the value given, which it must not show.
#[test]
fn a_pinned_command_repeats_the_vm_options() {
    let temp = TempDir::new();
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    let options = crate::RunOptions {
        backend: Some(Backend::Vm),
        vm: crate::VmOptions {
            cpus: Some(2),
            memory: Some("2GiB".parse().expect("a size")),
            env: env_flags(),
            ..network_options()
        },
        ..crate::RunOptions::default()
    };
    let pinned = pinned_command(
        &cx,
        "run",
        ".",
        PinnedOptions {
            workspace: None,
            output_schema: None,
            provider: None,
            target: None,
            harness: None,
            interaction: InteractionMode::Headless,
            prompt: Some(PinnedPrompt::Placeholder),
            prompt_append: &[],
            mode: PreflightMode::Run,
            name: None,
            remove: RemoveOnExit::Keep,
            harness_args: &[],
            options: &options,
        },
    );

    assert_eq!(
        pinned.choosing_harness().render(),
        "pandra run . --harness HARNESS --backend vm --cpus 2 --memory 2GiB --network-preset balanced --allow-host a.test:443 --allow-host b.test:8443 --publish 3000:3000 --env TOKEN --env HOME_DIR --headless --prompt ..."
    );
}

/// A VM option on a resume of a session that runs on the host is a usage error that names the
/// session.
#[tokio::test]
async fn resume_of_a_host_session_with_a_vm_option() {
    let temp = TempDir::new();
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    let id: SessionId = "abcdef0123456789abcdef0123456789".parse().expect("an ID");
    let record = pandra_state::testing::session_record(cx.dirs().data_dir(), id);
    let rows = [
        ("--cpus", vm_options(Some(2), None)),
        ("--memory", vm_options(None, Some("1GiB"))),
        ("--network-preset", network_only()),
        ("--allow-host", allow_hosts_only()),
        ("--publish", publish_only()),
        ("--env", env_only()),
    ];
    for (flag, vm) in rows {
        let request = crate::run::ResumeRequest {
            session: crate::session::SessionChoice::Named(id.to_string()),
            prompt: crate::run::ResumePrompt::Text("again".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: crate::RunOptions {
                vm,
                ..crate::RunOptions::default()
            },
        };

        let error = preflight_resume_in(&cx, request, &record, &run_id(), PreflightMode::Run)
            .await
            .expect_err("the preflight fails")
            .to_error_object();

        assert_eq!(
            (error.code, error.message),
            (
                ErrorCode::UsageError,
                format!("{flag} needs the vm backend; session abcdef012345 runs on the host")
            ),
            "{flag}"
        );
    }
}

/// The step of a busy published port writes Pandra's `--publish` with `PORT`, and leaves the
/// harness's own arguments after `--` as they were.
#[test]
fn a_busy_port_step_keeps_the_harness_arguments() {
    let temp = TempDir::new();
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    let busy: pandra_protocol::PublishSpec = "3000:1".parse().expect("a port");
    let options = crate::RunOptions {
        backend: Some(Backend::Vm),
        vm: crate::VmOptions {
            publish: vec![busy],
            ..crate::VmOptions::default()
        },
        ..crate::RunOptions::default()
    };
    let harness_args = [
        std::ffi::OsString::from("--publish"),
        std::ffi::OsString::from("3000:1"),
    ];
    let pinned = pinned_command(
        &cx,
        "run",
        ".",
        PinnedOptions {
            workspace: None,
            output_schema: None,
            provider: None,
            target: None,
            harness: None,
            interaction: InteractionMode::Headless,
            prompt: Some(PinnedPrompt::Placeholder),
            prompt_append: &[],
            mode: PreflightMode::Run,
            name: None,
            remove: RemoveOnExit::Keep,
            harness_args: &harness_args,
            options: &options,
        },
    );

    assert_eq!(
        pinned.with_published_port(busy).render(),
        "pandra run . --backend vm --publish PORT:1 --headless --prompt ... -- --publish 3000:1"
    );
}

/// Two `--publish` flags on one host port are refused from the arguments alone: on a run before
/// its reference is resolved, and on a resume before the session's state is read.
#[tokio::test]
async fn conflicting_publish_flags_are_refused_first() {
    let temp = TempDir::new();
    let cx = context(&temp, None, ContextOptions::default(), &[]);
    let options = crate::RunOptions {
        vm: crate::VmOptions {
            publish: vec![
                "3000:1".parse().expect("a port"),
                "3000:2".parse().expect("a port"),
            ],
            ..crate::VmOptions::default()
        },
        ..crate::RunOptions::default()
    };
    let message = "host port 3000 is published to two guest ports; publish each host port once";

    let mut run = request("./no-such-project");
    run.options = options.clone();
    let error = failure(&cx, &run).await;
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::UsageError, message)
    );

    let id: SessionId = "abcdef0123456789abcdef0123456789".parse().expect("an ID");
    let record = pandra_state::testing::session_record(cx.dirs().data_dir(), id);
    let resume = crate::run::ResumeRequest {
        session: crate::session::SessionChoice::Named(id.to_string()),
        prompt: crate::run::ResumePrompt::Text("again".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options,
    };
    let error = preflight_resume_in(&cx, resume.clone(), &record, &run_id(), PreflightMode::Run)
        .await
        .expect_err("the preflight fails")
        .to_error_object();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::UsageError, message)
    );

    // Through the entry points, before the session is selected: none named `nosuch` exists.
    let nosuch = crate::run::ResumeRequest {
        session: crate::session::SessionChoice::Named("nosuch".to_owned()),
        ..resume
    };
    let error = crate::run::dry_run::dry_run_resume(&cx, nosuch.clone())
        .await
        .expect_err("the dry run fails")
        .to_error_object();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::UsageError, message)
    );
    let outcome = crate::run::resume::resume(&cx, nosuch).await;
    assert_eq!(
        outcome.exit_code(),
        2,
        "a usage error, not a missing session"
    );
}
