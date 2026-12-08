//! The `init` and `build` operations against real directories.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use crate::common::Recorder;
use crate::common::block_on;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{BuildOutput, BuildRequest, Context, InitRequest, LockfileMode, build, init};
use pandra_package::{Limits, read_package_file};
use pandra_project::{INSTRUCTIONS_PLACEHOLDER, init_template};
use pandra_protocol::{ErrorCode, Event, NameSource, Phase};
use pandra_test_support::TempDir;

/// A context in the project `dir` under `temp`, where a repository lookup stops.
fn context(temp: &TempDir, dir: &Path) -> Context {
    ContextBuilder::new(dir)
        .var("HOME", "/home/me")
        .var("GIT_CEILING_DIRECTORIES", temp.path())
        .build()
        .expect("HOME is set")
}

/// A fresh directory named `name` inside a temporary one.
fn project_dir(temp: &TempDir, name: &str) -> std::path::PathBuf {
    let dir = temp.path().join(name);
    fs::create_dir(&dir).expect("create the directory");
    dir
}

#[test]
fn init_writes_the_template_and_placeholder() {
    let temp = TempDir::new();
    let dir = project_dir(&temp, "My_Agent");
    let document = block_on(init(&context(&temp, &dir), InitRequest::default())).expect("init");

    let expected = init_template(&"my-agent".parse().expect("valid name"));
    assert_eq!(
        fs::read_to_string(dir.join("pandra.toml")).expect("read"),
        expected
    );
    assert_eq!(
        fs::read_to_string(dir.join("instructions.md")).expect("read"),
        INSTRUCTIONS_PLACEHOLDER
    );
    assert_eq!(document.project.name, "my-agent");
    assert_eq!(document.project.name_source, NameSource::Directory);
    assert_eq!(document.project.created, ["pandra.toml", "instructions.md"]);
}

#[test]
fn init_keeps_an_existing_instructions_file() {
    let temp = TempDir::new();
    let dir = project_dir(&temp, "agent");
    fs::write(dir.join("instructions.md"), "mine\n").expect("write");
    let document = block_on(init(&context(&temp, &dir), InitRequest::default())).expect("init");

    assert_eq!(document.project.created, ["pandra.toml"]);
    assert_eq!(
        fs::read_to_string(dir.join("instructions.md")).expect("read"),
        "mine\n"
    );
}

#[test]
fn init_refuses_an_existing_definition() {
    let temp = TempDir::new();
    let dir = project_dir(&temp, "agent");
    fs::write(dir.join("pandra.toml"), "# mine\n").expect("write");
    let error = block_on(init(&context(&temp, &dir), InitRequest::default())).expect_err("exists");

    assert_eq!(error.code(), ErrorCode::ProjectExists);
    assert!(!dir.join("instructions.md").exists());
    assert_eq!(
        fs::read_to_string(dir.join("pandra.toml")).expect("read"),
        "# mine\n"
    );
}

#[test]
fn init_reports_an_existing_definition_before_the_missing_name() {
    let temp = TempDir::new();
    let dir = project_dir(&temp, "\u{65e5}\u{672c}\u{8a9e}");
    fs::write(dir.join("pandra.toml"), "# mine\n").expect("write");
    let error = block_on(init(&context(&temp, &dir), InitRequest::default())).expect_err("exists");

    assert_eq!(error.code(), ErrorCode::ProjectExists);
}

#[test]
fn init_without_a_derivable_name_fails() {
    let temp = TempDir::new();
    let dir = project_dir(&temp, "\u{65e5}\u{672c}\u{8a9e}");
    let error = block_on(init(&context(&temp, &dir), InitRequest::default())).expect_err("no name");

    assert_eq!(error.code(), ErrorCode::NameRequired);
    let object = error.to_error_object();
    assert_eq!(
        object.remediation[0].command.as_deref(),
        Some("pandra init --name NAME")
    );
    assert!(!dir.join("pandra.toml").exists());
}

fn build_request(output: &str) -> BuildRequest {
    BuildRequest {
        project: None,
        output: BuildOutput::File(output.into()),
        lockfile: LockfileMode::Frozen,
    }
}

fn initialized(temp: &TempDir) -> std::path::PathBuf {
    let dir = project_dir(temp, "reviewer");
    block_on(init(&context(temp, &dir), InitRequest::default())).expect("init");
    dir
}

#[test]
fn build_writes_a_readable_package_file() {
    let temp = TempDir::new();
    let dir = initialized(&temp);
    let document =
        block_on(build(&context(&temp, &dir), build_request("out.agent.tar"))).expect("build");

    let file = dir.join("out.agent.tar");
    assert_eq!(document.package.file.as_deref(), file.to_str());
    let bytes = fs::read(&file).expect("read the package file");
    let read = read_package_file(&bytes, &Limits::default()).expect("a valid package file");
    assert_eq!(read.artifact.digest(), document.package.package_digest);
    assert_eq!(read.tag, None);
    assert_eq!(document.package.name, "reviewer");
}

#[test]
fn build_of_a_path_writes_the_file_in_the_current_directory() {
    let temp = TempDir::new();
    let other = project_dir(&temp, "other");
    let reviewer = initialized(&temp);
    let request = BuildRequest {
        project: Some("../reviewer".into()),
        ..build_request("out.agent.tar")
    };
    let document = block_on(build(&context(&temp, &other), request)).expect("build");

    let file = other.join("out.agent.tar");
    assert!(file.is_file(), "the file is beside the user");
    assert!(!reviewer.join("out.agent.tar").exists());
    assert_eq!(document.package.file.as_deref(), file.to_str());
}

#[test]
fn build_names_the_agent_in_its_phase() {
    let temp = TempDir::new();
    let dir = initialized(&temp);
    let without_version = "name = \"reviewer\"\n";
    for (definition, subject) in [
        (None, "reviewer 0.1.0"),
        (Some(without_version), "reviewer"),
    ] {
        if let Some(definition) = definition {
            fs::write(dir.join("pandra.toml"), definition).expect("write the definition");
        }
        let events = Arc::new(Recorder::default());
        let cx = context(&temp, &dir).with_events(Arc::<Recorder>::clone(&events));
        block_on(build(&cx, build_request("out.agent.tar"))).expect("build");
        assert_eq!(
            *events.0.lock().expect("events lock"),
            [Event::Progress {
                phase: Phase::Building,
                subject: Some(subject.to_owned()),
            }]
        );
    }
}

#[test]
fn build_starts_the_agents_phase_after_its_base_is_built() {
    let temp = TempDir::new();
    let base = project_dir(&temp, "base");
    fs::write(
        base.join("pandra.toml"),
        "name = \"core\"\nversion = \"1.0.0\"\n",
    )
    .expect("write the base's definition");
    let dir = project_dir(&temp, "reviewer");
    fs::write(
        dir.join("pandra.toml"),
        "name = \"reviewer\"\nversion = \"0.1.0\"\n\n[base]\npath = \"../base\"\n",
    )
    .expect("write the definition");
    let events = Arc::new(Recorder::default());
    let cx = context(&temp, &dir).with_events(Arc::<Recorder>::clone(&events));
    block_on(build(&cx, build_request("out.agent.tar"))).expect("build");
    let building = |subject: &str| Event::Progress {
        phase: Phase::Building,
        subject: Some(subject.to_owned()),
    };
    assert_eq!(
        *events.0.lock().expect("events lock"),
        [building("core 1.0.0"), building("reviewer 0.1.0")]
    );
}

#[test]
fn build_replaces_an_existing_file_atomically() {
    let temp = TempDir::new();
    let dir = initialized(&temp);
    let file = dir.join("out.agent.tar");
    fs::write(&file, "old").expect("write");
    block_on(build(&context(&temp, &dir), build_request("out.agent.tar"))).expect("build");
    assert_ne!(fs::read(&file).expect("read"), b"old");

    let good = fs::read(&file).expect("read");
    fs::write(dir.join("pandra.toml"), "name = \n").expect("break the definition");
    let error = block_on(build(&context(&temp, &dir), build_request("out.agent.tar")))
        .expect_err("invalid");
    assert_eq!(error.code(), ErrorCode::ProjectInvalid);
    assert_eq!(fs::read(&file).expect("read"), good);
}

#[test]
fn project_not_found_has_a_step_only_in_the_current_directory() {
    let temp = TempDir::new();
    let empty = project_dir(&temp, "empty");
    std::os::unix::fs::symlink(&empty, temp.path().join("link")).expect("link to empty");
    let rows: [(&str, &str, Option<&str>, &[&str]); 5] = [
        ("in the directory", "empty", None, &["pandra init"]),
        ("dot", "empty", Some("."), &["pandra init"]),
        ("through a link", "link", None, &["pandra init"]),
        ("another directory", "", Some("empty"), &[]),
        ("missing", "", Some("missing"), &[]),
    ];
    for (label, at, project, expected) in rows {
        let request = BuildRequest {
            project: project.map(Into::into),
            ..build_request("out.agent.tar")
        };
        let error = block_on(build(&context(&temp, &temp.path().join(at)), request))
            .expect_err("no pandra.toml");
        let object = error.to_error_object();
        let steps: Vec<String> = object
            .remediation
            .into_iter()
            .map(|step| step.command.unwrap_or_default())
            .collect();
        assert_eq!(
            (object.code, steps),
            (
                ErrorCode::ProjectNotFound,
                expected.iter().map(|s| (*s).to_owned()).collect()
            ),
            "{label}"
        );
    }
}

/// A build without a lock update refuses a server under a name reserved for Pandra's answer tool
/// on the built package before its file is written.
#[test]
fn build_refuses_a_server_name_reserved_for_the_answer_tool() {
    let temp = TempDir::new();
    let dir = project_dir(&temp, "reviewer");
    fs::write(
        dir.join("pandra.toml"),
        "name = \"reviewer\"\nversion = \"0.1.0\"\n\n[mcp-servers.pandra_answer]\nurl = \"https://mcp.example.com/mcp\"\n",
    )
    .expect("write the definition");

    let error = block_on(build(&context(&temp, &dir), build_request("out.agent.tar")))
        .expect_err("a reserved name");

    assert_eq!(error.code(), ErrorCode::McpServerNameReserved);
    assert!(!dir.join("out.agent.tar").exists());
}
