//! The preflight of a run on the VM backend: every problem it finds comes before anything is
//! written, so a run that could never start leaves no session, run, or disk; a machine that
//! cannot run a VM never falls back to the host.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::NetworkMode;
use pandra_ops::{ContextOptions, RunRequest, WorkspaceChoice, dry_run};
use pandra_protocol::{
    Backend, BackendPlanDocument, ErrorCode, ErrorObject, HarnessKind, IssueCode, PlannedVar,
};
use pandra_test_support::{GitFixture, TempDir, git_env, link_git};
use serde_json::json;

use crate::common::command_with_env;
use crate::common::runs::RunFixture;
use crate::common::vm::{FAKE_VERSION, stage, vm_request, with_guest, written};

/// A fixture whose contexts have the test guest, with `config` as the configuration file.
async fn fixture(guest: &TempDir, config: &str) -> RunFixture {
    RunFixture::builder()
        .config_file(config)
        .options(with_guest(guest.path(), ContextOptions::default()))
        .build()
        .await
}

fn codes(error: &ErrorObject) -> Vec<IssueCode> {
    error.issues.iter().map(|issue| issue.code).collect()
}

/// Runs `request` and returns its error, after checking that it wrote nothing.
async fn refused(f: &RunFixture, request: RunRequest) -> ErrorObject {
    let outcome = f.run(request).await;
    assert_ne!(outcome.exit_code(), 0, "refused");
    assert_eq!(
        written(&f.data_dir()),
        Vec::<std::path::PathBuf>::new(),
        "nothing written"
    );
    f.last_error()
}

// The reason is the one a Linux machine gives.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn unsupported_machine() {
    let f = RunFixture::new().await;

    let error = refused(&f, vm_request()).await;

    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(codes(&error), [IssueCode::BackendUnsupported]);
    assert_eq!(
        error.issues[0].message,
        "the vm backend needs macOS 13 or later on Apple Silicon: not_mac_os"
    );
    assert_eq!(
        error.issues[0].details,
        Some(json!({ "reason": "not_mac_os" }))
    );
    assert_eq!(
        f.harness().invocations().len(),
        0,
        "the harness never started"
    );

    // The one step runs it on the host, as printed.
    let [step] = error.remediation.as_slice() else {
        panic!("one step: {:?}", error.remediation);
    };
    let printed = step.command.clone().expect("a command");
    assert!(printed.contains("--backend host"), "{printed}");
    let mut words = shlex::split(&printed).expect("a shell command line");
    words[0] = pandra_test_support::workspace_bin("pandra")
        .to_str()
        .expect("UTF-8")
        .to_owned();
    let cx = f.context(&[]);
    let out = command_with_env(&words[0], cx.env_vars())
        .args(&words[1..])
        .current_dir(cx.current_dir())
        .output()
        .expect("the step ran");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn refused_before_anything_is_written() {
    let guest = TempDir::new();
    let f = RunFixture::builder()
        .runners(&["docker"])
        .options(with_guest(guest.path(), ContextOptions::default()))
        .build()
        .await;
    f.define(
        "\n[mcp-servers.box]\npackage = \"oci\"\nname = \"ghcr.io/acme/box\"\nversion = \"1.0.0\"\n",
    );
    let rows = [
        (
            "oci_server",
            "",
            vec![
                IssueCode::VmServerUnsupported,
                IssueCode::VmAssetMissing,
                IssueCode::VmAssetMissing,
                IssueCode::VmAssetMissing,
                IssueCode::VmAssetMissing,
            ],
        ),
        (
            "bad_image_reference",
            "[vm]\nimage = \"ghcr.io/acme/base\"\n",
            vec![
                IssueCode::VmServerUnsupported,
                IssueCode::ValueInvalid,
                IssueCode::VmAssetMissing,
                IssueCode::VmAssetMissing,
                IssueCode::VmAssetMissing,
            ],
        ),
    ];
    for (name, config, expected) in rows {
        f.configure(config);
        let cx = f.context_with(
            ContextOptions {
                network: NetworkMode::Offline,
                ..f.options()
            },
            &[],
        );
        let outcome = f.run_in(&cx, vm_request()).await;
        assert_eq!(outcome.exit_code(), 1, "{name}");
        assert_eq!(
            written(&f.data_dir()),
            Vec::<std::path::PathBuf>::new(),
            "{name}"
        );
        let error = f.last_error();
        assert_eq!(codes(&error), expected, "{name}");
        // The package's server is what leaves the VM, so the user decides on the host.
        let host: Vec<bool> = error
            .remediation
            .iter()
            .filter(|step| {
                step.command
                    .as_deref()
                    .is_some_and(|command| command.contains("--backend host"))
            })
            .map(|step| step.needs_user)
            .collect();
        assert_eq!(host, [true], "{name}: {:?}", error.remediation);
    }
}

/// The `details.part` of each issue, in order.
fn parts(error: &ErrorObject) -> Vec<String> {
    error
        .issues
        .iter()
        .map(|issue| {
            issue.details.as_ref().expect("details")["part"]
                .as_str()
                .expect("a part")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn assets_offline() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;
    let cx = f.context_with(
        ContextOptions {
            network: NetworkMode::Offline,
            ..f.options()
        },
        &[],
    );

    let outcome = f.run_in(&cx, vm_request()).await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(written(&f.data_dir()), Vec::<std::path::PathBuf>::new());
    let error = f.last_error();
    assert_eq!(parts(&error), ["kernel", "guest", "image", "harness"]);
    assert_eq!(codes(&error), [IssueCode::VmAssetMissing; 4]);
    // The message goes on to name each other build that lies beside the workspace's binary,
    // which differs from one checkout to another.
    let guest = &error.issues[1].message;
    assert!(
        guest.starts_with(&format!(
            "this build of pandra pins no guest binary and found none of its version and commit beside {}; build one with `cargo xtask build-vm` in the checkout pandra was built from, put a Linux arm64 build of the same commit beside it as pandra-guest, or set [vm] guest to a Linux arm64 build of pandra",
            pandra_test_support::workspace_bin("pandra").display()
        )),
        "{guest}"
    );
    assert_eq!(f.conversations().len(), 0);
}

#[tokio::test]
async fn no_harness_version() {
    let temp = pandra_test_support::TempDir::new();
    let f = RunFixture::builder()
        .without_harness()
        .options(with_guest(temp.path(), ContextOptions::default()))
        .build()
        .await;
    let request = RunRequest {
        harness: Some(HarnessKind::ClaudeCode),
        ..vm_request()
    };

    let error = refused(&f, request).await;

    assert_eq!(codes(&error), [IssueCode::HarnessNotFound]);
    assert_eq!(
        error.issues[0].message,
        "no version of claude-code is known for the VM: set one, or install claude-code on the host"
    );
    let steps: Vec<_> = error
        .remediation
        .iter()
        .filter_map(|step| step.command.clone())
        .collect();
    assert!(
        steps
            .iter()
            .any(|step| step.ends_with("harness use claude-code@VERSION")),
        "{steps:?}"
    );
}

#[tokio::test]
async fn a_configured_version_needs_no_host_harness() {
    let temp = pandra_test_support::TempDir::new();
    let f = RunFixture::builder()
        .without_harness()
        .options(with_guest(temp.path(), ContextOptions::default()))
        .build()
        .await;
    f.configure(&stage(&f));
    let cx = f.context_with(
        ContextOptions {
            network: NetworkMode::Offline,
            ..f.options()
        },
        &[],
    );

    let plan = dry_run(&cx, vm_request()).await.expect("planned");

    assert_eq!(plan.problems, Vec::new());
    assert!(
        !f.data_dir()
            .join("harnesses/claude-code")
            .join(FAKE_VERSION)
            .exists(),
        "nothing is installed on the host"
    );
}

#[tokio::test]
async fn assets_fetched_at_start() {
    let stand_in = TempDir::new();
    let f = fixture(
        &stand_in,
        &format!("[harnesses.claude-code]\nversion = \"{FAKE_VERSION}\"\n"),
    )
    .await;
    let guest = f.temp.path().join("guest-pandra");
    fs::write(&guest, "a guest").expect("write the guest");
    f.configure(&format!(
        "[vm]\nguest = \"{}\"\n\n[harnesses.claude-code]\nversion = \"{FAKE_VERSION}\"\n",
        guest.display()
    ));

    let plan = dry_run(&f.context(&[]), vm_request())
        .await
        .expect("planned");

    assert_eq!(plan.problems, Vec::new());
    let kernel = format!("kernel {}", pandra_vm::pins().kernel.version);
    let image = format!("image {}", pandra_vm::pins().base_image);
    let harness = format!("harness claude-code {FAKE_VERSION} (linux-arm64)");
    for part in [kernel, image, harness] {
        assert!(
            plan.checked_at_start.contains(&part),
            "{part}: {:?}",
            plan.checked_at_start
        );
    }
}

#[tokio::test]
async fn image_reference_bound() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;
    let prefix = "registry.test/";
    let suffix = ":1";
    let rows = [
        (512, Vec::<IssueCode>::new()),
        (513, vec![IssueCode::ValueInvalid]),
    ];
    for (bytes, expected) in rows {
        let path: String = "a/".repeat((bytes - prefix.len() - suffix.len()) / 2);
        let mut reference = format!("{prefix}{}{suffix}", path.trim_end_matches('/'));
        while reference.len() < bytes {
            reference.insert(prefix.len(), 'b');
        }
        assert_eq!(reference.len(), bytes);
        f.configure(&format!("[vm]\nimage = \"{reference}\"\n"));

        let plan = dry_run(&f.context(&[]), vm_request())
            .await
            .expect("planned");

        let found: Vec<IssueCode> = plan
            .problems
            .iter()
            .map(|problem| problem.issue.code)
            .filter(|code| *code == IssueCode::ValueInvalid)
            .collect();
        assert_eq!(found, expected, "{bytes} bytes");
    }
}

#[tokio::test]
async fn cpus_past_the_range() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;
    let mut request = vm_request();
    request.options.vm.cpus = Some(64);

    let outcome = f.run(request).await;

    assert_eq!(outcome.exit_code(), 2);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "--cpus 64 is outside what this host allows (1 to 8 CPUs)"
    );
    assert_eq!(written(&f.data_dir()), Vec::<std::path::PathBuf>::new());
}

#[tokio::test]
async fn workspace_holds_pandras_directories() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;
    f.configure(&stage(&f));
    let data = f.data_dir();
    let parent = data.parent().expect("a parent").to_path_buf();
    let sibling = parent.join("other");
    fs::create_dir_all(&sibling).expect("a sibling");
    let in_dir = |dir: &std::path::Path, backend: Backend| {
        let mut request = vm_request();
        request.workspace = WorkspaceChoice::Directory(dir.to_path_buf());
        request.options.backend = Some(backend);
        request
    };

    let error = refused(&f, in_dir(&parent, Backend::Vm)).await;
    assert_eq!(codes(&error), [IssueCode::VmWorkspaceTooBroad]);
    let details = error.issues[0].details.clone().expect("details");
    assert_eq!(
        (&details["share"], &details["kind"]),
        (&json!("workspace"), &json!("data"))
    );
    assert!(
        error.remediation.iter().any(|step| step
            .command
            .as_deref()
            .is_some_and(|command| command.contains("--workspace DIR"))),
        "{:?}",
        error.remediation
    );

    let cx = f.context(&[]);
    let sibling_plan = dry_run(&cx, in_dir(&sibling, Backend::Vm))
        .await
        .expect("planned");
    assert_eq!(sibling_plan.problems, Vec::new(), "a sibling");
    let host_plan = dry_run(&cx, in_dir(&parent, Backend::Host))
        .await
        .expect("planned");
    assert_eq!(host_plan.problems, Vec::new(), "on the host");
}

#[tokio::test]
async fn a_worktree_shares_its_git_dir_checked() {
    let temp = pandra_test_support::TempDir::new();
    let f = RunFixture::builder()
        .options(with_guest(temp.path(), ContextOptions::default()))
        .build()
        .await;
    let repo = GitFixture::init(&f.project());
    repo.commit_all("the agent");
    link_git(&f.bin());
    // The data directory inside the repository's Git directory.
    let git_data = f.project().join(".git/pandra-data");
    let extra = [("XDG_DATA_HOME", git_data.display().to_string())];
    let cx = f.context(&extra);
    let mut request = vm_request();
    request.workspace = WorkspaceChoice::Worktree;

    let outcome = f.run_in(&cx, request).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let shares: Vec<_> = error
        .issues
        .iter()
        .filter(|issue| issue.code == IssueCode::VmWorkspaceTooBroad)
        .map(|issue| issue.details.clone().expect("details")["share"].clone())
        .collect();
    assert_eq!(shares, [json!("git")], "{error:?}");
    assert_eq!(
        written(&git_data.join("pandra")),
        Vec::<std::path::PathBuf>::new()
    );
}

/// `--backend` is refused before the reference is resolved, so a refusal the flag decides is
/// not hidden behind the reference's error.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_flag_is_refused_before_the_reference() {
    let f = RunFixture::new().await;
    let rows = [
        (
            "--backend vm",
            pandra_ops::RunOptions {
                backend: Some(Backend::Vm),
                ..pandra_ops::RunOptions::default()
            },
            ErrorCode::PreflightFailed,
        ),
        (
            "--backend host --cpus 2",
            pandra_ops::RunOptions {
                backend: Some(Backend::Host),
                vm: pandra_ops::VmOptions {
                    cpus: Some(2),
                    memory: None,
                    ..pandra_ops::VmOptions::default()
                },
                ..pandra_ops::RunOptions::default()
            },
            ErrorCode::UsageError,
        ),
    ];
    for (name, options, code) in rows {
        let request = RunRequest {
            reference: "missing-agent".to_owned(),
            options,
            ..vm_request()
        };

        let error = refused(&f, request).await;

        assert_eq!(error.code, code, "{name}: {error:?}");
    }
}

#[tokio::test]
async fn host_run_unchanged() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;

    let plan = dry_run(&f.context(&[]), crate::common::runs::request())
        .await
        .expect("planned");

    assert_eq!(plan.problems, Vec::new());
    assert_eq!(plan.plan.backend, BackendPlanDocument::Host);
}

/// The Git directory an external workspace shares comes only from a linked worktree whose link
/// Git names back, and never from Pandra's own directories: a `.git` the guest of an earlier run
/// planted is refused, and so is a worktree of a repository inside Pandra's cache.
#[tokio::test]
async fn a_workspace_chooses_no_git_share() {
    let rows: [(&str, Setup, IssueCode); 4] = [
        (
            "a planted .git naming a cache entry",
            plant_commondir,
            IssueCode::ValueInvalid,
        ),
        (
            "a worktree of a cached repository",
            worktree_of_cache,
            IssueCode::VmWorkspaceTooBroad,
        ),
        ("a .git naming nothing", name_nothing, IssueCode::IoError),
        (
            "a back-link that does not resolve",
            dangling_back_link,
            IssueCode::IoError,
        ),
    ];
    for (name, setup, code) in rows {
        let guest = TempDir::new();
        let f = RunFixture::builder()
            .options(with_guest(guest.path(), ContextOptions::default()))
            .build()
            .await;
        link_git(&f.bin());
        let cx = f.context(&[]);
        let workspace = f.temp.path().join("external");
        fs::create_dir(&workspace).expect("the workspace");
        setup(&workspace, cx.dirs().cache_dir());
        let request = RunRequest {
            workspace: WorkspaceChoice::Directory(workspace),
            ..vm_request()
        };

        let error = refused(&f, request).await;

        let found: Vec<(IssueCode, serde_json::Value)> = error
            .issues
            .iter()
            .map(|issue| {
                (
                    issue.code,
                    issue.details.clone().unwrap_or_default()["share"].clone(),
                )
            })
            .filter(|(_, share)| *share == json!("git"))
            .collect();
        assert_eq!(found, [(code, json!("git"))], "{name}: {error:?}");
    }
}

/// What a row of [`a_workspace_chooses_no_git_share`] makes of the workspace, given Pandra's
/// cache directory.
type Setup = fn(&Path, &Path);

/// A Git repository inside Pandra's cache, as its Git cache keeps one.
fn cached_repository(cache: &Path) -> PathBuf {
    let repo = cache.join("git/entry");
    fs::create_dir_all(&repo).expect("the cache entry");
    GitFixture::init(&repo).commit_all("cached");
    repo
}

fn plant_commondir(workspace: &Path, cache: &Path) {
    let common = cached_repository(cache).join(".git");
    let planted = workspace.join(".wt");
    fs::create_dir_all(planted.join("refs")).expect("the planted Git directory");
    fs::write(workspace.join(".git"), "gitdir: .wt\n").expect("the .git file");
    fs::write(planted.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    fs::write(planted.join("commondir"), format!("{}\n", common.display())).expect("commondir");
}

fn worktree_of_cache(workspace: &Path, cache: &Path) {
    let repo = cached_repository(cache);
    fs::remove_dir(workspace).expect("make room for the worktree");
    let out = std::process::Command::new("git")
        .args(["-C", &repo.to_string_lossy(), "worktree", "add", "--detach"])
        .arg(workspace)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn dangling_back_link(workspace: &Path, _cache: &Path) {
    let repo = workspace.with_file_name("backlink-repo");
    fs::create_dir(&repo).expect("the repository");
    GitFixture::init(&repo).commit_all("first");
    fs::remove_dir(workspace).expect("make room for the worktree");
    let out = std::process::Command::new("git")
        .args(["-C", &repo.to_string_lossy(), "worktree", "add", "--detach"])
        .arg(workspace)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let name = workspace.file_name().expect("a name");
    fs::write(
        repo.join(".git/worktrees").join(name).join("gitdir"),
        "/nonexistent/pandra-test/.git\n",
    )
    .expect("the back-link");
}

fn name_nothing(workspace: &Path, _cache: &Path) {
    fs::write(workspace.join(".git"), "gitdir: /nonexistent/pandra-test\n").expect("the .git file");
}

/// A linked worktree whose link Git names back shares its repository's Git directory read and
/// write; a repository whose `.git` file names its Git directory itself, as a submodule's or a
/// `--separate-git-dir` repository's does, runs and shares none.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_linked_worktree_shares_its_git_dir() {
    let rows: [(&str, &[&str], bool); 2] = [
        ("a linked worktree", &["worktree", "add", "--detach"], true),
        (
            "a separate Git directory",
            &["init", "--separate-git-dir"],
            false,
        ),
    ];
    for (name, args, shared) in rows {
        let guest = TempDir::new();
        let f = crate::common::vm::vm_fixture(
            guest.path(),
            &pandra_test_support::Scenario::answer("Done."),
        )
        .await;
        link_git(&f.bin());
        let root = f.temp.path();
        let repo = root.join("repo");
        fs::create_dir(&repo).expect("the repository");
        GitFixture::init(&repo).commit_all("first");
        let workspace = root.join("workspace");
        let mut git = command_with_env("git", &git_env(root));
        if shared {
            git.arg("-C").arg(&repo).args(args).arg(&workspace);
        } else {
            git.args(args)
                .arg(root.join("separate.git"))
                .arg(&workspace);
        }
        let out = git.output().expect("run git");
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let request = RunRequest {
            workspace: WorkspaceChoice::Directory(workspace),
            ..vm_request()
        };

        let outcome = f.run(request).await;

        f.assert_ok(&outcome);
        let boot: serde_json::Value = serde_json::from_slice(
            &fs::read(guest.path().join("boot.json")).expect("the boot file"),
        )
        .expect("JSON");
        let git_mounts: Vec<&serde_json::Value> = boot["mounts"]
            .as_array()
            .expect("mounts")
            .iter()
            .filter(|mount| mount["name"] == "git")
            .collect();
        let expected = if shared {
            let common = fs::canonicalize(repo.join(".git")).expect("the Git directory");
            vec![json!({"name": "git", "path": common.to_string_lossy(), "read_only": false})]
        } else {
            Vec::new()
        };
        assert_eq!(
            git_mounts.into_iter().cloned().collect::<Vec<_>>(),
            expected,
            "{name}"
        );
        // The guest's Git trusts each shared directory whose owner it checks.
        let gitconfig = boot["files"]
            .as_array()
            .expect("files")
            .iter()
            .find(|file| file["path"] == "/etc/gitconfig")
            .and_then(|file| file["contents"].as_str())
            .expect("the guest's Git configuration");
        let safe: Vec<&str> = gitconfig
            .lines()
            .filter_map(|line| line.strip_prefix("\tdirectory = "))
            .collect();
        let workspace_share = boot["mounts"]
            .as_array()
            .expect("mounts")
            .iter()
            .find(|mount| mount["name"] == "workspace")
            .and_then(|mount| mount["path"].as_str())
            .expect("the workspace's share");
        let mut trusted = vec![format!("\"{workspace_share}\"")];
        trusted.extend(
            expected
                .iter()
                .map(|mount| format!("\"{}\"", mount["path"].as_str().expect("a path"))),
        );
        assert_eq!(safe, trusted, "{name}");
    }
}

/// A new `--worktree` run from a repository whose `.git` an earlier guest replaced, so that it
/// names another repository's Git directory, is refused before the worktree is made in it.
#[tokio::test]
async fn a_worktree_from_a_planted_git_file_is_refused() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;
    link_git(&f.bin());
    let other = f.temp.path().join("other-repo");
    fs::create_dir(&other).expect("the other repository");
    let head = GitFixture::init(&other).commit_all("other");
    let project = f.project();
    let planted = project.join(".wt");
    fs::create_dir_all(planted.join("refs")).expect("the planted Git directory");
    fs::write(project.join(".git"), "gitdir: .wt\n").expect("the .git file");
    fs::write(planted.join("HEAD"), format!("{head}\n")).expect("HEAD");
    fs::write(
        planted.join("commondir"),
        format!("{}\n", other.join(".git").display()),
    )
    .expect("commondir");
    let request = RunRequest {
        workspace: WorkspaceChoice::Worktree,
        ..vm_request()
    };

    let error = refused(&f, request).await;

    let found: Vec<(IssueCode, serde_json::Value)> = error
        .issues
        .iter()
        .map(|issue| {
            (
                issue.code,
                issue.details.clone().unwrap_or_default()["share"].clone(),
            )
        })
        .filter(|(_, share)| *share == json!("git"))
        .collect();
    assert_eq!(
        found,
        [(IssueCode::ValueInvalid, json!("git"))],
        "{error:?}"
    );
    let listed = command_with_env("git", &git_env(f.temp.path()))
        .arg("-C")
        .arg(&other)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("run git");
    let worktrees = String::from_utf8_lossy(&listed.stdout)
        .matches("worktree ")
        .count();
    assert_eq!(worktrees, 1, "no worktree was made in the other repository");
}

/// `--env` flags of `(name, value)` pairs.
fn env_flags(pairs: &[(&str, Option<&str>)]) -> Vec<pandra_ops::EnvFlag> {
    pairs
        .iter()
        .map(|(name, value)| pandra_ops::EnvFlag {
            name: name.parse().expect("a name"),
            value: value.map(str::to_owned),
        })
        .collect()
}

/// A dry run lists each variable `--env` passes by name only, with the origin `--env`, in place
/// of a configured one of its name, and leaves out one the host does not set.
#[tokio::test]
async fn env_flags_in_the_dry_run() {
    let guest = TempDir::new();
    let f = fixture(
        &guest,
        "[defaults.env]\nLAYERED = \"config\"\nKEPT = \"config\"\n",
    )
    .await;
    let mut request = vm_request();
    request.options.vm.env = env_flags(&[
        ("LAYERED", Some("flag-91ab")),
        ("FROM_HOST", None),
        ("NOT_ON_HOST", None),
    ]);

    let plan = dry_run(
        &f.context(&[("FROM_HOST", "host-7c2e".to_owned())]),
        request,
    )
    .await
    .expect("planned");

    let rows: Vec<(String, Option<String>, String)> = plan
        .plan
        .environment
        .iter()
        .map(|var| match var {
            PlannedVar::Literal {
                name,
                value,
                origin,
            } => (name.clone(), Some(value.clone()), origin.word()),
            PlannedVar::Inherited { name, origin } => (name.clone(), None, origin.word()),
            PlannedVar::Secret { name, .. } => panic!("no secret: {name}"),
        })
        .collect();
    let row = |name: &str, value: Option<&str>, word: &str| {
        (name.to_owned(), value.map(str::to_owned), word.to_owned())
    };
    assert_eq!(
        rows,
        [
            row("KEPT", Some("config"), "defaults"),
            row("LAYERED", None, "--env"),
            row("FROM_HOST", None, "--env"),
        ]
    );
    let document = serde_json::to_string(&plan).expect("JSON");
    for value in ["flag-91ab", "host-7c2e"] {
        assert!(!document.contains(value), "{value} in {document}");
    }
}

/// A name the run reserves is a problem of the dry run that names the flag: Pandra's own, a name
/// the adapter sets, one it sets only in a guest, one that names the guest's certificate bundle,
/// and the harness's credential.
#[tokio::test]
async fn a_reserved_env_flag_is_a_problem() {
    let guest = TempDir::new();
    let f = fixture(&guest, "").await;
    let rows = [
        (
            "PANDRA_MARK",
            "--env PANDRA_MARK is a reserved name: PANDRA_* is set by Pandra",
        ),
        (
            "CLAUDE_CONFIG_DIR",
            "--env CLAUDE_CONFIG_DIR is a reserved name: set by Pandra for claude-code",
        ),
        (
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "--env CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC is a reserved name: set by Pandra for claude-code",
        ),
        (
            "NODE_EXTRA_CA_CERTS",
            "--env NODE_EXTRA_CA_CERTS is a reserved name: set by Pandra to the VM's certificate bundle",
        ),
        (
            "ANTHROPIC_API_KEY",
            "--env ANTHROPIC_API_KEY is a reserved name: a target's credential; set it with `pandra config target set --login`",
        ),
    ];
    for (name, message) in rows {
        let mut request = vm_request();
        request.options.vm.env = env_flags(&[(name, Some("x")), ("FINE", Some("y"))]);

        let plan = dry_run(&f.context(&[]), request).await.expect("planned");

        let reserved: Vec<&str> = plan
            .problems
            .iter()
            .filter(|problem| problem.issue.code == IssueCode::EnvReserved)
            .map(|problem| problem.issue.message.as_str())
            .collect();
        assert_eq!(reserved, [message], "{name}");
    }
}
