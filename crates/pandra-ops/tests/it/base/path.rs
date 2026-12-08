//! Path bases: building, inheriting, cycles, and the errors that name a base's lockfile.

use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{Fixture, first_step, notes_entry};
use pandra_fs::NetworkMode;
use pandra_ops::{
    BuildOutput, BuildRequest, ComponentSelector, LockRequestMode, LockfileMode, OpError, build,
};
use pandra_project::LockMode;
use pandra_protocol::{BuildDocument, ErrorCode};

use super::{built, skills, write_project};

#[tokio::test]
async fn a_path_base_is_built_from_its_directory() {
    let fixture = Fixture::new();
    write_project(
        &fixture.root.path().join("base"),
        "reviewer",
        "",
        &["triage", "review"],
    );
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &["review"],
    );

    let package = built(&fixture, NetworkMode::Offline).await.expect("built");

    assert_eq!(skills(&package), ["review", "triage"]);
    let instructions = package
        .tree()
        .file("instructions.md")
        .expect("instructions");
    assert_eq!(instructions.contents(), b"reviewer rules.\n\nmine rules.\n");
    let review = package
        .tree()
        .file("skills/review/SKILL.md")
        .expect("the skill");
    assert!(
        review.contents().ends_with(b"mine\n"),
        "the project's own skill replaces the base's"
    );
    assert!(!fixture.project().join("pandra.lock").exists());
    assert!(!fixture.root.path().join("base/pandra.lock").exists());
}

#[tokio::test]
async fn a_cycle_of_path_bases_fails() {
    let fixture = Fixture::new();
    write_project(
        &fixture.root.path().join("base"),
        "reviewer",
        "\n[base]\npath = \"../project\"\n",
        &["triage"],
    );
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );

    let error = built(&fixture, NetworkMode::Offline)
        .await
        .expect_err("a cycle");

    assert_eq!(error.code(), ErrorCode::BaseCycle);
    let project = fs::canonicalize(fixture.project()).expect("canonical");
    let base = fs::canonicalize(fixture.root.path().join("base")).expect("canonical");
    let chain = format!(
        "{} -> {} -> {}",
        project.display(),
        base.display(),
        project.display()
    );
    let message = error.to_error_object().message;
    assert!(message.ends_with(&chain), "{message}");
}

#[tokio::test]
async fn a_base_of_a_base_is_inherited() {
    let fixture = Fixture::new();
    write_project(
        &fixture.root.path().join("core"),
        "core",
        "",
        &["core-skill"],
    );
    write_project(
        &fixture.root.path().join("base"),
        "reviewer",
        "\n[base]\npath = \"../core\"\n",
        &[],
    );
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );

    let package = built(&fixture, NetworkMode::Offline).await.expect("built");

    assert_eq!(skills(&package), ["core-skill"]);
    let instructions = package
        .tree()
        .file("instructions.md")
        .expect("instructions");
    assert_eq!(
        instructions.contents(),
        b"core rules.\n\nreviewer rules.\n\nmine rules.\n"
    );
}

/// The error of building the fixture's project, whose `[base]` on line 6 names `../base`, a
/// project with `tables`, locked, whose lockfile `spoil` then breaks, with the base's directory.
async fn base_lockfile_error(
    label: &str,
    fixture: &Fixture,
    tables: &str,
    spoil: impl FnOnce(&Path),
) -> (OpError, PathBuf) {
    base_error(label, fixture, tables, spoil, NetworkMode::Offline).await
}

/// [`base_lockfile_error`], with a build that may fetch what `spoil` took away.
async fn base_lockfile_error_online(
    label: &str,
    fixture: &Fixture,
    tables: &str,
    spoil: impl FnOnce(&Path),
) -> (OpError, PathBuf) {
    base_error(label, fixture, tables, spoil, NetworkMode::Online).await
}

async fn base_error(
    label: &str,
    fixture: &Fixture,
    tables: &str,
    spoil: impl FnOnce(&Path),
    network: NetworkMode,
) -> (OpError, PathBuf) {
    let base = fixture.root.path().join("base");
    write_project(&base, "reviewer", tables, &[]);
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, base.clone()),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .unwrap_or_else(|error| panic!("{label}: the base is locked: {error}"));
    spoil(&base);
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );
    let Err(error) = build_in(fixture, network).await else {
        panic!("{label}: the base's build is refused");
    };
    (error, fs::canonicalize(&base).expect("canonical"))
}

/// Builds the fixture's project into a file from its lockfile, offline.
async fn build_frozen(fixture: &Fixture) -> Result<BuildDocument, OpError> {
    build_in(fixture, NetworkMode::Offline).await
}

/// [`build_frozen`], online.
async fn build_online(fixture: &Fixture) -> Result<BuildDocument, OpError> {
    build_in(fixture, NetworkMode::Online).await
}

async fn build_in(fixture: &Fixture, network: NetworkMode) -> Result<BuildDocument, OpError> {
    build(
        &fixture.context(network),
        BuildRequest {
            project: None,
            output: BuildOutput::File(fixture.root.path().join("out.pandra")),
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
}

/// Follows the error's step, `pandra lock` in the base's directory, and builds again.
async fn follow_the_step(label: &str, fixture: &Fixture, base_dir: &Path) {
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, base_dir.to_owned()),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .unwrap_or_else(|error| panic!("{label}: the step succeeds: {error}"));
    build_frozen(fixture)
        .await
        .unwrap_or_else(|error| panic!("{label}: built after the step: {error}"));
}

/// Checks that `error` names the lockfile of the base at `base_dir` and the `[base]` that names
/// the base, says `what` of the lockfile, and gives one step: `pandra lock` in the base's
/// directory, since the base is another project and `--lock-update` never updates it.
fn assert_names_the_base_lockfile(label: &str, error: &OpError, base_dir: &Path, what: &str) {
    let object = error.to_error_object();
    assert_eq!(
        object.message,
        format!(
            "pandra.toml:6: `[base]` names the agent at {}, whose own lockfile {} {what}",
            base_dir.display(),
            base_dir.join("pandra.lock").display()
        ),
        "{label}: {what}"
    );
    assert_lock_step(label, error, base_dir);
}

/// Checks that `error`'s one step is `pandra lock` run in `base_dir`.
fn assert_lock_step(label: &str, error: &OpError, base_dir: &Path) {
    let steps: Vec<(String, String)> = error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| (step.description, step.command.unwrap_or_default()))
        .collect();
    assert_eq!(
        steps,
        [(
            format!("update the base's lockfile, run in {}", base_dir.display()),
            "pandra lock".to_owned()
        )],
        "{label}: the one step locks the base in its directory"
    );
}

#[tokio::test]
async fn base_lockfile_problems_are_named_with_their_step() {
    struct Row {
        label: &'static str,
        tamper: fn(&Path),
        code: ErrorCode,
        what: &'static str,
    }
    let rows = [
        Row {
            // The base's pandra.toml drops the Git skill its lockfile pins. (Locking a project
            // without sources writes no lockfile, so one that gains its first skill is missing,
            // not stale.)
            label: "stale",
            tamper: |base| write_project(base, "reviewer", "", &[]),
            code: ErrorCode::LockfileStale,
            what: "is out of date with the base's pandra.toml (1 difference)",
        },
        Row {
            // A base's lockfile that an older Pandra wrote is named as such, not as a count of
            // differences.
            label: "older version",
            tamper: |base| {
                let lockfile = base.join("pandra.lock");
                let text = fs::read_to_string(&lockfile).expect("read the base's lockfile");
                fs::write(
                    &lockfile,
                    text.replacen("version = 1\n", "version = 0\n", 1),
                )
                .expect("an older lockfile");
            },
            code: ErrorCode::LockfileStale,
            what: "is out of date with the base's pandra.toml: pandra.lock was written by an older Pandra (version 0; this Pandra writes 1)",
        },
        Row {
            label: "missing",
            tamper: |base| fs::remove_file(base.join("pandra.lock")).expect("removed"),
            code: ErrorCode::LockfileMissing,
            what: "is missing, and the base's pandra.toml has sources it pins",
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        let skill = fixture.tdd_skill("tag = \"v1\"");
        let (error, base_dir) = base_lockfile_error(row.label, &fixture, &skill, row.tamper).await;

        assert_eq!(error.code(), row.code, "{}", row.label);
        assert_names_the_base_lockfile(row.label, &error, &base_dir, row.what);
        follow_the_step(row.label, &fixture, &base_dir).await;
    }
}

/// A deeper base's lockfile is named as that base's, not as the lockfile of the base above it.
#[tokio::test]
async fn a_deeper_base_lockfile_is_named_as_its_own() {
    let fixture = Fixture::new();
    let deeper = fixture.root.path().join("deeper");
    write_project(&deeper, "core", &fixture.tdd_skill("tag = \"v1\""), &[]);
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, deeper.clone()),
            LockRequestMode::Run(LockMode::Sync),
        )
        .await
        .expect("the deeper base is locked");
    fs::remove_file(deeper.join("pandra.lock")).expect("removed");
    let base = fixture.root.path().join("base");
    write_project(&base, "reviewer", "\n[base]\npath = \"../deeper\"\n", &[]);
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &[],
    );

    let error = built(&fixture, NetworkMode::Offline)
        .await
        .expect_err("the deeper base's lockfile is missing");

    assert_eq!(error.code(), ErrorCode::LockfileMissing);
    let message = error.to_error_object().message;
    let canonical = |dir: &Path| fs::canonicalize(dir).expect("canonical");
    let own = canonical(&deeper).join("pandra.lock");
    let above = canonical(&base).join("pandra.lock");
    assert!(
        message.contains(&format!("whose own lockfile {} is missing", own.display()))
            && !message.contains(&above.display().to_string()),
        "{message}"
    );
    assert_lock_step("deeper base", &error, &canonical(&deeper));
}

#[tokio::test]
async fn a_path_base_must_be_a_directory() {
    let fixture = Fixture::new();
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../missing\"\n",
        &[],
    );

    let error = built(&fixture, NetworkMode::Offline)
        .await
        .expect_err("no base");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    let message = error.to_error_object().message;
    assert!(message.contains("[base]"), "{message}");
}

#[tokio::test]
async fn a_path_base_keeps_the_step_that_pins_its_source_again() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry("1.4.0", "active", &[])]);
    let server = fixture.registry_server("notes", "io.github.acme/notes", "");
    let (error, base_dir) = base_lockfile_error_online("moved registry", &fixture, &server, |_| {
        fixture.serve_registry(vec![notes_entry("1.5.0", "active", &[])]);
        fs::remove_dir_all(fixture.dirs().data_dir().join("sources")).expect("empty the store");
    })
    .await;

    assert_eq!(
        (error.code(), first_step(&error)),
        (
            ErrorCode::McpRegistryEntryNotFound,
            (
                "pandra lock --upgrade --mcp notes".to_owned(),
                format!("choose another version, run in {}", base_dir.display())
            )
        )
    );
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, base_dir),
            LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::McpServer(
                "notes".to_owned(),
            )))),
        )
        .await
        .expect("the step succeeds");
    build_online(&fixture).await.expect("built after the step");
}
