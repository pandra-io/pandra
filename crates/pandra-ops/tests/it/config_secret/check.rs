//! `pandra config secret check`: one read, the override first, and nothing of the value or of a
//! child's output in what it prints.

use super::*;

/// The value a `command` source prints in the check's rows: 40 characters, so that a cut of it
/// still shows a run of its characters.
const LONG_CANARY: &str = "chk-0123456789abcdefghijklmnopqrstuvwxyz";

/// An executable script in `dir` that appends a line to `marker` each time it runs, then runs
/// `rest`.
fn marked_script(
    dir: &std::path::Path,
    file: &str,
    marker: &std::path::Path,
    rest: &str,
) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join(file);
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho ran >> '{}'\n{rest}\n", marker.display()),
    )
    .expect("write the script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

/// Lines in `marker`, or 0 when the script never ran.
fn runs(marker: &std::path::Path) -> usize {
    std::fs::read_to_string(marker).map_or(0, |text| text.lines().count())
}

/// Fails when `json` holds any run of eight characters of `canary`.
fn assert_no_run_of(json: &str, canary: &str) {
    let dir = TempDir::new();
    std::fs::write(dir.path().join("out.json"), json).expect("write");
    for start in 0..=canary.len() - 8 {
        assert_secret_absent(dir.path(), &canary[start..start + 8]);
    }
}

/// A row of `secret_check_says_whether_the_value_resolves`.
struct CheckRow<'a> {
    row: &'a str,
    secret: &'a str,
    extra: &'a [(&'a str, &'a str)],
    /// The code of its error, or `None` when it resolves.
    code: Option<ErrorCode>,
    /// A marker file and the lines it holds afterwards.
    marker: Option<(&'a str, usize)>,
    /// How the commands of the error's steps start, one for each.
    steps: &'a [&'a str],
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of seven rows")]
fn secret_check_says_whether_the_value_resolves() {
    let inputs = Inputs::new(&ToolScenario::default());
    let dir = inputs.dir.path();
    let printer = marked_script(
        dir,
        "print.sh",
        &dir.join("print.marker"),
        &format!("printf {LONG_CANARY}"),
    );
    let overridden = marked_script(dir, "over.sh", &dir.join("over.marker"), "printf other");
    let config = format!(
        "{}\n[secrets.cmd]\ncommand = \"{}\"\n\n[secrets.unset]\nenv = \"UNSET_VAR\"\n\n\
         [secrets.tok]\ncommand = \"{}\"\n\n[secrets.fails]\ncommand = \"./fail.sh\"\n\n\
         [secrets.kc]\nkeychain = {{ service = \"pandra\", account = \"kc\" }}\n\n\
         [secrets.multi]\ncommand = \"printf x >&2\\nexit 1\"\n",
        inputs.config(),
        printer.display(),
        overridden.display()
    );
    let setup = Setup::new(&config);
    // Relative to the configuration file's directory, where a command source runs.
    let config_dir = setup.file().parent().expect("a directory").to_path_buf();
    marked_script(
        &config_dir,
        "fail.sh",
        &dir.join("fail.marker"),
        &format!("printf {LONG_CANARY} >&2; exit 1"),
    );
    let rows = [
        CheckRow {
            row: "command",
            secret: "cmd",
            extra: &[],
            code: None,
            marker: Some(("print.marker", 1)),
            steps: &[],
        },
        CheckRow {
            row: "env unset",
            secret: "unset",
            extra: &[],
            code: Some(ErrorCode::SecretMissing),
            marker: None,
            steps: &[],
        },
        CheckRow {
            row: "override",
            secret: "tok",
            extra: &[("PANDRA_SECRET_TOK", LONG_CANARY)],
            code: None,
            marker: Some(("over.marker", 0)),
            steps: &[],
        },
        CheckRow {
            row: "command fails",
            secret: "fails",
            extra: &[],
            code: Some(ErrorCode::SecretUnreadable),
            marker: Some(("fail.marker", 1)),
            steps: &["/bin/sh -c "],
        },
        CheckRow {
            row: "a command of two lines, which a step on one line cannot hold",
            secret: "multi",
            extra: &[],
            code: Some(ErrorCode::SecretUnreadable),
            marker: None,
            steps: &[],
        },
        CheckRow {
            row: "no keychain",
            secret: "kc",
            extra: &[],
            code: Some(ErrorCode::SecretStoreUnavailable),
            marker: None,
            steps: &[],
        },
        CheckRow {
            row: "undefined",
            secret: "nope",
            extra: &[],
            code: Some(ErrorCode::UsageError),
            marker: None,
            steps: &["pandra config secret set nope"],
        },
    ];
    for CheckRow {
        row,
        secret,
        extra,
        code,
        marker,
        steps,
    } in rows
    {
        let cx = cx(&setup, &inputs, extra);
        let (json, found, found_steps) = match block_on(config_secret_check(&cx, name(secret))) {
            Ok(document) => {
                assert_eq!(
                    (document.secret.as_str(), document.resolves),
                    (secret, true),
                    "{row}"
                );
                (
                    serde_json::to_string(&document).expect("json"),
                    None,
                    vec![],
                )
            }
            Err(error) => {
                let object = error.to_error_object();
                let found_steps = object
                    .remediation
                    .iter()
                    .filter_map(|step| step.command.clone())
                    .collect();
                (
                    serde_json::to_string(&object).expect("json"),
                    Some(object.code),
                    found_steps,
                )
            }
        };
        assert_eq!(found, code, "{row}: {json}");
        assert_eq!(found_steps.len(), steps.len(), "{row}: {found_steps:?}");
        for (found, start) in found_steps.iter().zip(steps) {
            assert!(found.starts_with(start), "{row}: {found}");
        }
        if let Some((file, lines)) = marker {
            assert_eq!(runs(&dir.join(file)), lines, "{row}");
        }
        assert_no_run_of(&json, LONG_CANARY);
    }
    assert_eq!(setup.text(), config);
    // The step, run as printed from another directory, runs the command the check ran.
    let error = block_on(config_secret_check(
        &cx(&setup, &inputs, &[]),
        name("fails"),
    ))
    .expect_err("still failing")
    .to_error_object();
    let step = error.remediation[0].command.clone().expect("a command");
    let status = std::process::Command::new("sh")
        .args(["-c", &step])
        .current_dir(dir)
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run the step");
    assert_eq!(status.code(), Some(1));
    assert_eq!(runs(&dir.join("fail.marker")), 3);
    // A command of two lines gets a step that says what to run, with no command to copy.
    let error = block_on(config_secret_check(
        &cx(&setup, &inputs, &[]),
        name("multi"),
    ))
    .expect_err("failing")
    .to_error_object();
    let steps: Vec<(Option<&str>, bool)> = error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.as_deref(),
                step.description
                    .starts_with("Run the command of [secrets.multi] in "),
            )
        })
        .collect();
    assert_eq!(steps, [(None, true)]);
}
