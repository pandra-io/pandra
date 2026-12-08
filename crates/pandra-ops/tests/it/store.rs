//! Routing references, building into the store, and loading package files, against real
//! directories with a fixed clock.

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Context, ContextOptions, InitRequest,
    InspectForm, InspectRequest, LoadRequest, LockfileMode, OpError, ResolvedAgent, SaveRequest,
    StoredAgent, TrustRequest, agent_inspect, agent_load, agent_rm, agent_save, agent_trust, build,
    init, resolve_agent,
};
use pandra_package::{Digest, Limits, max_package_file_bytes, read_package_file};
use pandra_protocol::{BuildDocument, ErrorCode, Identity, Issue, IssueCode, LocalName, Reference};
use pandra_state::{Force, NameOrigin, Store};
use pandra_test_support::{TempDir, hermetic_env, skip_as_root};

use crate::common::block_on;
use crate::common::steps;

/// The home directory of a test, inside its temporary directory.
fn home(temp: &TempDir) -> PathBuf {
    temp.path().join("home")
}

/// A context started in `dir`, with its home in `temp` and `config_file` given with
/// `--config-file`.
fn context_with(temp: &TempDir, dir: &Path, config_file: Option<&str>) -> Context {
    ContextBuilder::new(dir)
        .vars(hermetic_env(temp.path()))
        .options(ContextOptions {
            config_file: config_file.map(PathBuf::from),
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set")
}

fn context(temp: &TempDir, dir: &Path) -> Context {
    context_with(temp, dir, None)
}

/// A project named `reviewer` made by `pandra init`.
fn project(temp: &TempDir) -> PathBuf {
    project_in(temp, "reviewer", None)
}

/// Writes the configuration file at its default location.
fn configure(temp: &TempDir, text: &str) {
    let dir = home(temp).join(".config").join("pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("config.toml"), text).expect("write the configuration");
}

fn local_name(name: &str) -> LocalName {
    LocalName::try_new(name).expect("a valid name")
}

fn build_into_store(cx: &Context, name: Option<&str>) -> Result<BuildDocument, OpError> {
    block_on(build(
        cx,
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: name.map(local_name),
            },
            lockfile: LockfileMode::Frozen,
        },
    ))
}

fn build_file(cx: &Context, file: &str) -> BuildDocument {
    block_on(build(
        cx,
        BuildRequest {
            project: None,
            output: BuildOutput::File(file.into()),
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("build a package file")
}

fn data(temp: &TempDir) -> PathBuf {
    home(temp).join(".local").join("share").join("pandra")
}

/// The names in `dir`, sorted; none when it does not exist.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

/// The hex digests of the stored packages.
fn stored(temp: &TempDir) -> Vec<String> {
    entries(&data(temp).join("store").join("packages").join("sha256"))
}

fn remediation(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| step.command.unwrap_or_default())
        .collect()
}

#[test]
fn build_stores_under_the_manifest_name_and_moves_on_rebuild() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);

    let first = build_into_store(&cx, None).expect("build").package;
    assert_eq!(
        (
            first.local_name.as_deref(),
            first.previous_digest,
            first.unchanged,
            first.file.as_deref()
        ),
        (Some("reviewer"), None, false, None)
    );
    assert_eq!(stored(&temp), [first.package_digest.hex()]);

    fs::write(dir.join("instructions.md"), "Review the diff.\n").expect("edit the instructions");
    let second = build_into_store(&cx, None).expect("rebuild").package;
    assert_eq!(
        (
            second.local_name.as_deref(),
            second.previous_digest,
            second.unchanged
        ),
        (Some("reviewer"), Some(first.package_digest), false)
    );
    assert!(
        second.previous_deleted,
        "nothing else held the first package"
    );
    assert_eq!(stored(&temp), [second.package_digest.hex()]);
    assert!(
        entries(&data(&temp).join("tmp")).is_empty(),
        "the first package's files are deleted once the locks are released"
    );

    let third = build_into_store(&cx, None).expect("build again").package;
    assert_eq!(
        (third.package_digest, third.previous_digest, third.unchanged),
        (second.package_digest, None, true)
    );
    assert!(!third.previous_deleted);
}

#[test]
fn build_with_name_lists_configured_settings() {
    let temp = TempDir::new();
    let dir = project(&temp);
    configure(
        &temp,
        r#"
[secrets.tok]
keychain = { service = "pandra", account = "tok" }

[secrets.def]
keychain = { service = "pandra", account = "def" }

[secrets.ext]
keychain = { service = "pandra", account = "ext" }

[secrets.mcp]
keychain = { service = "pandra", account = "mcp" }

[mcp.m]
inputs.token = { secret = "mcp" }

[agents."rev"]
target = "work"
env.TOKEN = { secret = "tok" }
mcp.x = "m"

[targets.work]
harness = "claude-code"
env.TOKEN = { secret = "def" }
env.EXTRA = { secret = "ext" }
"#,
    );

    let document = build_into_store(&context(&temp, &dir), Some("rev")).expect("build");
    assert_eq!(document.package.local_name.as_deref(), Some("rev"));
    assert_eq!(
        document.package.settings,
        ["env.TOKEN.secret", "mcp.x", "target"]
    );
    // The secrets a run reads: the agent's TOKEN replaces the target's, whose EXTRA stays, and
    // the MCP configuration the agent names.
    assert_eq!(document.package.secrets, ["ext", "mcp", "tok"]);
}

#[test]
fn build_refuses_a_name_the_configuration_uses() {
    let temp = TempDir::new();
    let dir = project(&temp);
    configure(
        &temp,
        "[agents.\"reviewer\"]\ntarget = \"work\"\n[targets.work]\nharness = \"claude-code\"\n",
    );

    let error = build_into_store(&context(&temp, &dir), None).expect_err("the name is used");
    assert_eq!(error.code(), ErrorCode::NameInUse);
    assert_eq!(remediation(&error), ["pandra build --name reviewer"]);
    assert_eq!(stored(&temp), Vec::<String>::new());
    assert_eq!(entries(&data(&temp).join("tmp")), Vec::<String>::new());
}

/// How many of `issues` say that the configuration cannot be read.
fn unreadable(issues: &[Issue]) -> usize {
    issues
        .iter()
        .filter(|issue| issue.code == IssueCode::ConfigurationUnreadable)
        .count()
}

#[test]
fn unreadable_configuration_counts_as_using_every_name() {
    let temp = TempDir::new();
    let dir = project(&temp);
    configure(&temp, "[agents\n");
    let cx = context(&temp, &dir);

    let error = build_into_store(&cx, None).expect_err("every name counts as used");
    assert_eq!(error.code(), ErrorCode::NameInUse);
    assert_eq!(unreadable(&error.to_error_object().issues), 1);

    let document = build_into_store(&cx, Some("reviewer")).expect("--name needs no configuration");
    assert_eq!(unreadable(&document.warnings), 1);
}

#[test]
fn failed_record_write_leaves_no_package() {
    if skip_as_root() {
        return;
    }
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    Store::open(cx.dirs()).expect("create the store");
    // `names.json` cannot be written into a read-only `store/`, while `store/packages/sha256`
    // and `tmp/`, which publishing and deleting a package use, stay writable.
    let store_dir = data(&temp).join("store");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o500)).expect("chmod");

    let error = build_into_store(&cx, None).expect_err("names.json cannot be written");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    assert_eq!(error.code(), ErrorCode::IoError);
    let names = store_dir.join("names.json");
    assert!(
        error
            .to_error_object()
            .message
            .starts_with(&format!("{}: ", names.display())),
        "the build failed writing the record, after publishing: {error}"
    );
    assert_eq!(stored(&temp), Vec::<String>::new());
}

#[test]
fn missing_named_configuration_fails_the_build() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context_with(&temp, &dir, Some("missing.toml"));

    let error = build_into_store(&cx, None).expect_err("the named file is missing");
    assert_eq!(error.code(), ErrorCode::ConfigurationNotFound);
    assert_eq!(
        error.to_error_object().message,
        format!(
            "{}: the configuration file chosen by --config-file does not exist",
            dir.join("missing.toml").display()
        )
    );
    assert_eq!(stored(&temp), Vec::<String>::new());
}

#[test]
fn load_reads_a_package_file_under_its_name() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let built = build_file(&cx, "reviewer.agent.tar").package;

    let loaded = block_on(agent_load(
        &cx,
        LoadRequest {
            file: "reviewer.agent.tar".into(),
            name: None,
        },
    ))
    .expect("load")
    .package;
    assert_eq!(loaded.package_digest, built.package_digest);
    assert_eq!(loaded.local_name.as_deref(), Some("reviewer"));

    let names = Store::open(cx.dirs())
        .expect("open the store")
        .names()
        .expect("read the names");
    let file = fs::canonicalize(dir.join("reviewer.agent.tar")).expect("canonical path");
    assert_eq!(
        names
            .get(&local_name("reviewer"))
            .map(|record| &record.origin),
        Some(&NameOrigin::Load {
            file: file.to_str().expect("UTF-8").to_owned(),
        })
    );
}

#[test]
fn load_refuses_oversized_and_invalid_files() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let max = max_package_file_bytes(&Limits::default());

    // A sparse file one byte over the bound: only checking its size before reading reports it
    // with its size, where a read capped at the bound would not know it.
    let oversized = dir.join("big.agent.tar");
    File::create(&oversized)
        .and_then(|file| file.set_len(max + 1))
        .expect("create the file");
    // A FIFO with no writer: finishing at all shows that opening it did not wait.
    let fifo = dir.join("fifo.agent.tar");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo: {status}");
    let random = dir.join("random.agent.tar");
    fs::write(&random, b"\x8f\x02not a package file\xff").expect("write the file");

    let load = |file: &Path| {
        block_on(agent_load(
            &cx,
            LoadRequest {
                file: file.to_owned(),
                name: None,
            },
        ))
        .expect_err("not a package file")
    };
    let error = load(&oversized);
    assert_eq!(error.code(), ErrorCode::PackageFileInvalid);
    let canonical = fs::canonicalize(&oversized).expect("canonical path");
    assert_eq!(
        error.to_error_object().message,
        format!(
            "{}: the file has {} bytes, more than the {max} a package file can have",
            canonical.display(),
            max + 1
        )
    );
    assert_eq!(load(&random).code(), ErrorCode::PackageFileInvalid);
    let not_regular = load(&fifo);
    assert_eq!(
        (
            not_regular.code(),
            not_regular
                .to_error_object()
                .message
                .ends_with(": it is not a regular file")
        ),
        (ErrorCode::PackageFileInvalid, true),
        "{not_regular:?}"
    );
    assert_eq!(stored(&temp), Vec::<String>::new());
}

/// The store records a loaded file's path as text, so a path that is not UTF-8 is refused
/// before anything is stored.
#[cfg(target_os = "linux")]
#[test]
fn load_refuses_a_package_file_whose_path_is_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    build_file(&cx, "reviewer.agent.tar");
    let file = dir.join(OsStr::from_bytes(b"reviewer-\xff.agent.tar"));
    fs::rename(dir.join("reviewer.agent.tar"), &file).expect("rename the package file");

    let error = block_on(agent_load(&cx, LoadRequest { file, name: None })).expect_err("not UTF-8");

    assert_eq!(error.code(), ErrorCode::PathInvalid);
    assert_eq!(stored(&temp), Vec::<String>::new());
}

/// Where `input` leads, or the code it fails with.
fn route(cx: &Context, input: &str) -> Result<ResolvedAgent, ErrorCode> {
    block_on(resolve_agent(cx, input)).map_err(|error| error.code())
}

#[test]
fn resolve_routes_each_kind() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let old = build_into_store(&cx, None).expect("build").package;
    fs::write(dir.join("instructions.md"), "Review the diff.\n").expect("edit the instructions");
    let digest = build_into_store(&cx, None)
        .expect("rebuild")
        .package
        .package_digest;
    build_file(&cx, "reviewer.agent.tar");
    let package = Store::open(cx.dirs())
        .expect("open the store")
        .package(&digest)
        .expect("look up")
        .expect("the package is stored");
    let stored_reviewer = ResolvedAgent::Stored(StoredAgent {
        identity: Identity::LocalName(local_name("reviewer")),
        reference: format!("reviewer@{digest}"),
        package,
        held_by: pandra_state::HeldBy::LocalName,
    });
    let canonical = |path: &Path| fs::canonicalize(path).expect("canonical path");

    let rows = [
        (
            ".".to_owned(),
            Ok(ResolvedAgent::Project {
                dir: canonical(&dir),
            }),
        ),
        (
            "./reviewer.agent.tar".to_owned(),
            Ok(ResolvedAgent::PackageFile {
                path: canonical(&dir.join("reviewer.agent.tar")),
            }),
        ),
        ("reviewer".to_owned(), Ok(stored_reviewer.clone())),
        (digest.to_string(), Ok(stored_reviewer)),
        (
            format!("reviewer@{}", old.package_digest),
            Err(ErrorCode::NameMoved),
        ),
        (
            "ghcr.io/acme/reviewer".to_owned(),
            Err(ErrorCode::ReferenceWithoutTag),
        ),
        (
            "github.com/a/b".to_owned(),
            Ok(ResolvedAgent::Remote {
                reference: Reference::parse("github.com/a/b").expect("a Git reference"),
                input: "github.com/a/b".to_owned(),
            }),
        ),
    ];
    for (input, want) in rows {
        assert_eq!(route(&cx, &input), want, "{input}");
    }

    let error = block_on(resolve_agent(&cx, "reviewer.agent.tar")).expect_err("not a local name");
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert!(
        error
            .to_error_object()
            .message
            .contains("`./reviewer.agent.tar`"),
        "the path that exists is suggested: {error}"
    );

    // A copy of the project in another directory builds the same package.
    let copy = temp.path().join("rev");
    fs::create_dir(&copy).expect("create the copy");
    for file in ["pandra.toml", "instructions.md"] {
        fs::copy(dir.join(file), copy.join(file)).expect("copy the project");
    }
    build_into_store(&context(&temp, &copy), Some("rev")).expect("a second name for the digest");
    assert_eq!(
        route(&cx, &digest.to_string()),
        Err(ErrorCode::AmbiguousDigest)
    );
}

/// A project and a copy of it in another directory, built into the store under the names
/// `reviewer` and `rev`, which share its digest.
fn ambiguous(temp: &TempDir) -> (Context, Digest) {
    let dir = project(temp);
    let cx = context(temp, &dir);
    build_into_store(&cx, Some("reviewer")).expect("build");
    let copy = project_in(temp, "rev", Some("reviewer"));
    let digest = build_into_store(&context(temp, &copy), Some("rev"))
        .expect("a second name for the digest")
        .package
        .package_digest;
    (cx, digest)
}

#[test]
fn an_unknown_name_points_at_the_listing() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);

    let error = block_on(agent_inspect(
        &cx,
        InspectRequest {
            form: InspectForm::Json,
            reference: "nosuch".to_owned(),
        },
    ))
    .expect_err("no such name");
    let removal = block_on(agent_rm(
        &cx,
        AgentRemoveRequest {
            references: vec!["nosuch".to_owned()],
            force: Force::No,
        },
    ))
    .expect_err("no such name to remove");

    for error in [error, removal] {
        assert_eq!(
            steps(&error.to_error_object()),
            [(Some("pandra agent list".to_owned()), false)]
        );
    }
}

#[test]
fn save_and_inspect_take_a_digest_several_names_hold() {
    let temp = TempDir::new();
    let (cx, digest) = ambiguous(&temp);

    let inspected = block_on(agent_inspect(
        &cx,
        InspectRequest {
            form: InspectForm::Json,
            reference: digest.to_string(),
        },
    ))
    .expect("inspected by digest");
    assert_eq!(inspected.agent.package_digest, digest);
    let saved = block_on(agent_save(
        &cx,
        SaveRequest {
            reference: digest.to_string(),
            output: "saved.agent.tar".into(),
        },
    ))
    .expect("saved by digest");
    let bytes = fs::read(&saved.file.path).expect("the saved file");
    let read = read_package_file(&bytes, &Limits::default()).expect("a package file");
    assert_eq!(read.artifact.digest(), digest);
}

/// A digest that only built names hold needs no approval: `agent trust` offers no step.
#[test]
fn trust_of_a_digest_built_names_hold_offers_no_step() {
    let temp = TempDir::new();
    let (cx, digest) = ambiguous(&temp);

    let error = block_on(agent_trust(
        &cx,
        TrustRequest {
            reference: digest.to_string(),
        },
    ))
    .expect_err("nothing to approve");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::UsageError);
    assert_eq!(
        object.message,
        format!("{digest} names packages built from local projects, which need no approval")
    );
    assert_eq!(steps(&object), []);
}

/// The steps of `agent trust` for a digest a built name and a loaded one hold name only the
/// loaded one, whose approval applies, and the step runs.
#[test]
fn trust_steps_of_a_shared_digest_run() {
    let temp = TempDir::new();
    let dir = project(&temp);
    let cx = context(&temp, &dir);
    let file = temp.path().join("loaded.agent.tar");
    block_on(build(
        &cx,
        BuildRequest {
            project: None,
            output: BuildOutput::File(file.clone()),
            lockfile: LockfileMode::Frozen,
        },
    ))
    .expect("the package file");
    // The load comes first, since a load renames every name its digest has.
    let digest = block_on(agent_load(
        &cx,
        LoadRequest {
            file,
            name: Some("loaded".parse().expect("a name")),
        },
    ))
    .expect("loaded")
    .package
    .package_digest;
    build_into_store(&cx, Some("reviewer")).expect("build");

    let trust = block_on(agent_trust(
        &cx,
        TrustRequest {
            reference: digest.to_string(),
        },
    ))
    .expect_err("ambiguous")
    .to_error_object();
    assert_eq!(
        steps(&trust),
        [(Some(format!("pandra agent trust loaded@{digest}")), true)]
    );
    let step = trust.remediation[0].command.clone().expect("a command");
    block_on(agent_trust(
        &cx,
        TrustRequest {
            reference: step["pandra agent trust ".len()..].to_owned(),
        },
    ))
    .expect("the step runs");
}

/// Builds the project in `project`, relative to the context's directory, into the store under
/// its manifest name.
fn build_path_into_store(cx: &Context, project: &str) -> Result<BuildDocument, OpError> {
    block_on(build(
        cx,
        BuildRequest {
            project: Some(project.into()),
            output: BuildOutput::Store { name: None },
            lockfile: LockfileMode::Frozen,
        },
    ))
}

/// A project made by `pandra init` in `temp/dir`, named `name` or after the directory.
fn project_in(temp: &TempDir, dir: &str, name: Option<&str>) -> PathBuf {
    let dir = temp.path().join(dir);
    fs::create_dir(&dir).expect("create the project directory");
    let request = InitRequest {
        name: name.map(|name| name.parse().expect("a valid agent name")),
    };
    block_on(init(&context(temp, &dir), request)).expect("init");
    dir
}

#[test]
fn build_of_a_path_builds_that_directory() {
    let temp = TempDir::new();
    let other = project_in(&temp, "other", None);
    let reviewer = project(&temp);

    let first = build_path_into_store(&context(&temp, &other), "../reviewer")
        .expect("build of a path")
        .package;
    assert_eq!(first.local_name.as_deref(), Some("reviewer"));

    fs::write(reviewer.join("instructions.md"), "Review the diff.\n").expect("edit");
    let second = build_into_store(&context(&temp, &reviewer), None)
        .expect("build in the project, which moves the name")
        .package;
    assert_eq!(second.previous_digest, Some(first.package_digest));
}

#[test]
fn a_name_in_use_message_escapes_the_directory() {
    let temp = TempDir::new();
    let first = project_in(&temp, "a", Some("app"));
    build_into_store(&context(&temp, &first), None).expect("the first build");
    let second = project_in(&temp, "b\u{1b}", Some("app"));
    fs::write(second.join("instructions.md"), "Other rules.\n").expect("edit");

    let error = build_path_into_store(&context(&temp, temp.path()), "b\u{1b}")
        .expect_err("the name holds another package");
    assert_eq!(error.code(), ErrorCode::NameInUse);
    let object = error.to_error_object();
    assert!(
        !object.message.contains('\u{1b}'),
        "the message shows the directory escaped: {:?}",
        object.message
    );
    let command = object.remediation[0].command.clone().expect("a command");
    assert!(
        command.contains("b\u{1b}"),
        "the step's command keeps the directory: {command:?}"
    );
}

#[test]
fn lock_update_of_a_directory_without_a_definition_leaves_nothing() {
    let temp = TempDir::new();
    fs::create_dir(temp.path().join("empty")).expect("create the directory");
    let error = block_on(build(
        &context(&temp, temp.path()),
        BuildRequest {
            project: Some("empty".into()),
            output: BuildOutput::Store { name: None },
            lockfile: LockfileMode::Update,
        },
    ))
    .expect_err("no pandra.toml");
    assert_eq!(error.code(), ErrorCode::ProjectNotFound);
    assert_eq!(entries(&data(&temp).join("locks")), Vec::<String>::new());
}
