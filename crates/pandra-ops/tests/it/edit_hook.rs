//! `pandra add --hook` and `pandra remove --hook` in a project with files in `hooks/`.

use crate::common;
use crate::scripted_prompter::ScriptedPrompter;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AddHookRequest, Answer, ContextOptions, Interaction, OpError, Question,
    RemoveComponentsRequest, add_hook, remove,
};
use pandra_package::HookEvent;
use pandra_project::ComponentSelector;
use pandra_protocol::{AddDocument, ComponentKind, ErrorCode, HookSummary};
use pandra_test_support::TempDir;

/// The tables of the definition the rows start from: `[env]` before `[plugins.p]`, so a hook
/// written after `[env]` lands before the plugin.
const TABLES: &str = "\n[env.TOKEN]\nrequired = true\n\n[plugins.p]\npath = \"p\"\n";

/// A fixture whose project has the plugin `p` and the executable `hooks/format.sh` and
/// `hooks/deny.sh`.
fn fixture() -> Fixture {
    let fixture = Fixture::new();
    let project = fixture.project();
    for (path, text) in [
        ("p/.claude-plugin/plugin.json", r#"{"name":"p"}"#),
        (
            "p/skills/c/SKILL.md",
            "---\nname: c\ndescription: C.\n---\nC\n",
        ),
    ] {
        write(&project.join(path), text, 0o644);
    }
    write(&project.join("hooks/format.sh"), "#!/bin/sh\n", 0o755);
    write(&project.join("hooks/deny.sh"), "#!/bin/sh\n", 0o755);
    fixture
}

fn write(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("directory");
    fs::write(path, text).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode");
}

fn request(file: impl Into<PathBuf>, event: HookEvent, matcher: Option<&str>) -> AddHookRequest {
    AddHookRequest {
        file: file.into(),
        event,
        matcher: matcher.map(ToOwned::to_owned),
        timeout: None,
    }
}

async fn add_in(fixture: &Fixture, request: AddHookRequest) -> Result<AddDocument, OpError> {
    add_hook(&fixture.context(NetworkMode::Offline), request).await
}

fn definition(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.project().join("pandra.toml")).expect("read pandra.toml")
}

/// What the document reports for the one hook a call wrote: added, updated, or unchanged.
fn written(document: &AddDocument) -> (usize, usize, usize) {
    (
        document.added.len(),
        document.updated.len(),
        document.unchanged.len(),
    )
}

#[tokio::test]
async fn add_hook_writes_an_entry() {
    let fixture = fixture();
    fixture.define(TABLES);
    let head = format!("name = \"agent\"\n{TABLES}");
    let first =
        "\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/format.sh\"\n";
    let timed = "\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/format.sh\"\ntimeout = 30\n";
    let stop = "\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/format.sh\"\n";
    let post = "\n[[hooks]]\nevent = \"PostToolUse\"\ncommand = \"hooks/format.sh\"\n";
    let absolute = fixture.project().join("hooks/format.sh");
    let rows = [
        (
            "the first hook, after every table",
            request("hooks/format.sh", HookEvent::PreToolUse, Some("Bash")),
            (1, 0, 0),
            format!("{head}{first}"),
        ),
        (
            "another event, after the first",
            request("hooks/format.sh", HookEvent::Stop, None),
            (1, 0, 0),
            format!("{head}{first}{stop}"),
        ),
        (
            "a timeout, in place",
            AddHookRequest {
                timeout: Some(30),
                ..request("hooks/format.sh", HookEvent::PreToolUse, Some("Bash"))
            },
            (0, 1, 0),
            format!("{head}{timed}{stop}"),
        ),
        (
            "the same again",
            AddHookRequest {
                timeout: Some(30),
                ..request("hooks/format.sh", HookEvent::PreToolUse, Some("Bash"))
            },
            (0, 0, 1),
            format!("{head}{timed}{stop}"),
        ),
        (
            "no timeout removes it",
            request("hooks/format.sh", HookEvent::PreToolUse, Some("Bash")),
            (0, 1, 0),
            format!("{head}{first}{stop}"),
        ),
        (
            "an absolute path",
            request(absolute, HookEvent::PostToolUse, None),
            (1, 0, 0),
            format!("{head}{first}{stop}{post}"),
        ),
    ];
    for (name, request, counts, expected) in rows {
        let document = add_in(&fixture, request).await.expect(name);

        assert_eq!(written(&document), counts, "{name}");
        assert_eq!(definition(&fixture), expected, "{name}");
    }
}

#[tokio::test]
async fn a_written_match_all_matcher_is_the_entry_without_one() {
    let fixture = fixture();
    let stored =
        "\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"*\"\ncommand = \"hooks/format.sh\"\n";
    fixture.define(stored);

    let document = add_in(
        &fixture,
        request("hooks/format.sh", HookEvent::PreToolUse, None),
    )
    .await
    .expect("added");

    assert_eq!(written(&document), (0, 0, 1));
    assert_eq!(definition(&fixture), format!("name = \"agent\"\n{stored}"));
}

#[tokio::test]
async fn add_hook_expands_an_inline_list() {
    let fixture = fixture();
    fixture.define("hooks = [{ event = \"Stop\", command = \"hooks/deny.sh\" }]\n");

    add_in(
        &fixture,
        request("hooks/format.sh", HookEvent::PostToolUse, Some("Edit")),
    )
    .await
    .expect("added");

    assert_eq!(
        definition(&fixture),
        "name = \"agent\"\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n\n[[hooks]]\nevent = \"PostToolUse\"\nmatcher = \"Edit\"\ncommand = \"hooks/format.sh\"\n"
    );
}

#[tokio::test]
async fn add_hook_refuses_before_writing() {
    let fixture = fixture();
    let project = fixture.project();
    fixture.define(TABLES);
    add_in(&fixture, request("hooks/deny.sh", HookEvent::Stop, None))
        .await
        .expect("a first hook");
    write(&project.join("scripts/a.sh"), "#!/bin/sh\n", 0o755);
    symlink("format.sh", project.join("hooks/link.sh")).expect("link");
    let outside = TempDir::new();
    write(&outside.path().join("format.sh"), "#!/bin/sh\n", 0o755);
    symlink(outside.path(), project.join("hooks/team")).expect("link");
    fs::create_dir_all(project.join("hooks/dir")).expect("directory");
    write(&project.join("hooks/plain.sh"), "#!/bin/sh\n", 0o644);
    let lockfile = || fs::read_to_string(project.join("pandra.lock")).ok();
    let before = (definition(&fixture), lockfile());
    let rows = [
        (
            "outside hooks/",
            request("scripts/a.sh", HookEvent::Stop, None),
            ErrorCode::UsageError,
        ),
        (
            "a missing file",
            request("hooks/none.sh", HookEvent::Stop, None),
            ErrorCode::UsageError,
        ),
        (
            "a link",
            request("hooks/link.sh", HookEvent::Stop, None),
            ErrorCode::UsageError,
        ),
        (
            "a link to a directory outside the project",
            request("hooks/team/format.sh", HookEvent::Stop, None),
            ErrorCode::UsageError,
        ),
        (
            "a directory",
            request("hooks/dir", HookEvent::Stop, None),
            ErrorCode::UsageError,
        ),
        (
            "no execute permission",
            request("hooks/plain.sh", HookEvent::Stop, None),
            ErrorCode::SourceInvalid,
        ),
        (
            "a matcher on Stop",
            request("hooks/format.sh", HookEvent::Stop, Some("Bash")),
            ErrorCode::UsageError,
        ),
        (
            "a matcher that is refused",
            request("hooks/format.sh", HookEvent::PreToolUse, Some("(?=x)")),
            ErrorCode::UsageError,
        ),
    ];
    for (name, request, code) in rows {
        let error = add_in(&fixture, request)
            .await
            .expect_err(name)
            .to_error_object();

        assert_eq!(error.code, code, "{name}: {}", error.message);
        assert_eq!((definition(&fixture), lockfile()), before, "{name}");
    }
}

#[tokio::test]
async fn the_chmod_step_works() {
    let fixture = fixture();
    fixture.define("");
    let file = fixture.project().join("hooks/plain.sh");
    write(&file, "#!/bin/sh\n", 0o644);
    let error = add_in(&fixture, request("hooks/plain.sh", HookEvent::Stop, None))
        .await
        .expect_err("not runnable")
        .to_error_object();
    let steps: Vec<(Option<String>, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.clone(), step.needs_user))
        .collect();
    assert_eq!(
        steps,
        [(Some(format!("chmod u+x {}", file.display())), true)]
    );

    let status = Command::new("sh")
        .arg("-c")
        .arg(steps[0].0.as_deref().expect("a command"))
        .current_dir(TempDir::new().path())
        .status()
        .expect("run the step");
    assert!(status.success());
    add_in(&fixture, request("hooks/plain.sh", HookEvent::Stop, None))
        .await
        .expect("added after the step");
}

/// Two entries that run `hooks/format.sh` and one that runs `hooks/deny.sh`.
const THREE_HOOKS: &str = "\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/format.sh\"\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n\n[[hooks]]\nevent = \"PostToolUse\"\nmatcher = \"Edit|Write\"\ncommand = \"hooks/format.sh\"\n";

fn remove_request(file: &str) -> RemoveComponentsRequest {
    RemoveComponentsRequest {
        selector: Some(ComponentSelector::Hook(file.to_owned())),
    }
}

#[tokio::test]
async fn remove_hook_removes_every_entry_that_runs_the_file() {
    let fixture = fixture();
    fixture.define(THREE_HOOKS);
    let cx = fixture.context(NetworkMode::Offline);

    let error = remove(&cx, remove_request("hooks/none.sh"))
        .await
        .expect_err("no hook runs it")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::ComponentNotFound);
    for label in [
        "hook PreToolUse Bash hooks/format.sh",
        "hook Stop hooks/deny.sh",
        "hook PostToolUse Edit|Write hooks/format.sh",
    ] {
        assert!(error.message.contains(label), "{label}: {}", error.message);
    }

    let document = remove(&cx, remove_request("hooks/format.sh"))
        .await
        .expect("removed");

    let removed: Vec<(ComponentKind, Option<HookSummary>)> = document
        .removed
        .into_iter()
        .map(|change| (change.component, change.hook))
        .collect();
    let summary = |event: &str, matcher: &str| HookSummary {
        event: event.to_owned(),
        matcher: Some(matcher.to_owned()),
        runs: "hooks/format.sh".to_owned(),
        plugin: None,
    };
    assert_eq!(
        removed,
        [
            (ComponentKind::Hook, Some(summary("PreToolUse", "Bash"))),
            (
                ComponentKind::Hook,
                Some(summary("PostToolUse", "Edit|Write"))
            ),
        ]
    );
    assert_eq!(
        definition(&fixture),
        "name = \"agent\"\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n"
    );
    assert!(fixture.project().join("hooks/format.sh").is_file());
}

#[tokio::test]
async fn remove_off_a_terminal_names_the_hook_step() {
    let fixture = fixture();
    fixture.define(THREE_HOOKS);

    let error = remove(
        &fixture.context(NetworkMode::Offline),
        RemoveComponentsRequest { selector: None },
    )
    .await
    .expect_err("nothing is selected")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::UsageError);
    let commands: Vec<Option<&str>> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref())
        .collect();
    assert_eq!(commands, [Some("pandra remove --hook FILE")]);
}

#[tokio::test]
async fn the_picker_lists_hooks() {
    let fixture = fixture();
    fixture.define(
        "\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/format.sh\"\n\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Bash\"\ncommand = \"hooks/deny.sh\"\n",
    );
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![1])],
        Vec::new(),
    ));
    let cx = ContextBuilder::new(fixture.project())
        .vars(fixture.env())
        .options(ContextOptions {
            network: NetworkMode::Offline,
            interaction: Interaction::Terminal,
            ..ContextOptions::default()
        })
        .build()
        .expect("a context")
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    remove(&cx, RemoveComponentsRequest { selector: None })
        .await
        .expect("removed");

    let asked = prompter.asked();
    let Some(Question::Select { choices, .. }) = asked.first() else {
        panic!("a select: {asked:?}");
    };
    let cells: Vec<&str> = choices
        .iter()
        .map(|choice| choice.cells[0].as_str())
        .collect();
    assert_eq!(
        cells,
        [
            "hook Stop hooks/format.sh",
            "hook PreToolUse Bash hooks/deny.sh"
        ]
    );
    assert_eq!(
        definition(&fixture),
        "name = \"agent\"\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/format.sh\"\n"
    );
}
