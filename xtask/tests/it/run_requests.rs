//! The `run-requests` check, as `cargo xtask` runs it alone and in `lint` and `check`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use pandra_test_support::TempDir;

/// A checkout holding the directories the checks before `run-requests` read, each empty, and
/// each of `files`, a path under the tests of `pandra-ops` with its text.
fn checkout_with(files: &[(&str, &str)]) -> TempDir {
    let checkout = TempDir::new();
    for dir in [
        "crates/pandra-ops/src",
        "crates/pandra-cli/src",
        "crates/pandra-acp/src",
        "xtask",
    ] {
        fs::create_dir_all(checkout.path().join(dir)).expect("create a directory of the checkout");
    }
    for (file, text) in files {
        let path = checkout
            .path()
            .join("crates/pandra-ops/tests/it")
            .join(file);
        let parent = path.parent().expect("a file has a directory");
        fs::create_dir_all(parent).expect("create the file's directory");
        fs::write(&path, text).expect("write the test file");
    }
    checkout
}

/// Runs the xtask binary with `command` on `checkout`, with a `CARGO` that does not exist, so a
/// cargo step the command reaches fails at once.
fn xtask(checkout: &Path, command: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg(command)
        .env("CARGO_MANIFEST_DIR", checkout.join("xtask"))
        .env("CARGO", checkout.join("no-cargo"))
        .output()
        .expect("run xtask")
}

/// A struct expression that sets every field of `RunRequest`, from line 2 to line 16.
const EVERY_FIELD: &str = "fn f() {
let request = RunRequest {
    reference: \".\".to_owned(),
    prompt: PromptChoice::Text(\"x\".to_owned()),
    prompt_append: Vec::new(),
    workspace: WorkspaceChoice::Generated,
    name: None,
    remove: RemoveOnExit::Keep,
    provider: None,
    target: None,
    harness: None,
    output_schema: None,
    lockfile: LockfileMode::Frozen,
    interaction: InteractionMode::Headless,
    options: RunOptions::default(),
};
}";

/// Each file is a row named by its file name; the check reports the lines without a base, in the
/// order of the files and of their lines, and nothing for the rest.
#[test]
fn each_run_request_without_a_base_is_reported_by_its_line() {
    let checkout = checkout_with(&[
        ("every_field.rs", EVERY_FIELD),
        ("common/runs.rs", EVERY_FIELD),
        (
            "a_base.rs",
            "fn f() {\nlet request = RunRequest { prompt: text(\"x\"), ..request() };\n}\n",
        ),
        (
            "only_a_nested_base.rs",
            "fn f() {\nlet request = RunRequest { reference, options: RunOptions { detach: true, ..RunOptions::default() } };\n}\n",
        ),
        (
            "a_raw_path.rs",
            "fn f() {\nlet request = pandra_ops::r#RunRequest { reference, prompt };\n}\n",
        ),
        (
            "another_struct.rs",
            "fn f() {\nlet request = MemberRunRequest { reference };\n}\n",
        ),
        (
            "a_pattern.rs",
            "fn f() {\nlet RunRequest { reference, prompt } = request();\n}\n",
        ),
        (
            "inside_another_struct.rs",
            "fn f() {\nlet outer = Outer { request: RunRequest { reference } };\n}\n",
        ),
        (
            "inside_the_path.rs",
            "fn f() {\nlet outer = x::<{\nRunRequest { reference }\n}>\n::RunRequest { prompt };\n}\n",
        ),
        (
            "two_literals.rs",
            "fn f() {\nlet first = RunRequest { reference };\nlet between = 1;\nlet second = RunRequest { prompt };\n}\n",
        ),
    ]);

    let output = xtask(checkout.path(), "run-requests");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let reported: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("crates/"))
        .collect();
    assert_eq!(
        reported,
        [
            "crates/pandra-ops/tests/it/a_raw_path.rs:2: let request = pandra_ops::r#RunRequest { reference, prompt };",
            "crates/pandra-ops/tests/it/every_field.rs:2: let request = RunRequest {",
            "crates/pandra-ops/tests/it/inside_another_struct.rs:2: let outer = Outer { request: RunRequest { reference } };",
            "crates/pandra-ops/tests/it/inside_the_path.rs:3: RunRequest { reference }",
            "crates/pandra-ops/tests/it/inside_the_path.rs:5: ::RunRequest { prompt };",
            "crates/pandra-ops/tests/it/only_a_nested_base.rs:2: let request = RunRequest { reference, options: RunOptions { detach: true, ..RunOptions::default() } };",
            "crates/pandra-ops/tests/it/two_literals.rs:2: let first = RunRequest { reference };",
            "crates/pandra-ops/tests/it/two_literals.rs:4: let second = RunRequest { prompt };",
        ],
        "{stderr}"
    );
    assert_eq!(output.status.code(), Some(1), "{stderr}");
}

#[test]
fn a_full_run_request_fails_every_command_that_runs_the_check() {
    let checkout = checkout_with(&[(
        "planted.rs",
        "fn planted() {\nlet request = RunRequest { reference, prompt };\n}\n",
    )]);

    for command in ["run-requests", "lint", "check"] {
        let output = xtask(checkout.path(), command);

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{command}: {stderr}");
        assert!(
            stderr.contains(
                "crates/pandra-ops/tests/it/planted.rs:2: let request = RunRequest { reference, prompt };"
            ),
            "{command}: {stderr}"
        );
    }
}

#[test]
fn a_file_that_does_not_parse_fails_the_check() {
    let checkout = checkout_with(&[("broken.rs", "fn broken( {\n")]);

    let output = xtask(checkout.path(), "run-requests");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("crates/pandra-ops/tests/it/broken.rs: cannot parse"),
        "{stderr}"
    );
}
