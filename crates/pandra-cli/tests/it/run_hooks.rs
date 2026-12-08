//! What `pandra run`, `pandra resume`, their dry runs, and `pandra agent inspect` say about an
//! agent's hooks, and `--no-hooks` on both commands.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use pandra_test_support::Scenario;
use serde_json::{Value, json};

use crate::common;
use crate::runs;

use common::{assert_valid, json, text};
use runs::{RunFixture, stream};

/// The project's two hooks, after the definition `pandra init` wrote.
const HOOKS: &str = r#"
[[hooks]]
event = "PreToolUse"
matcher = "Bash"
command = "hooks/deny.sh"

[[hooks]]
event = "Stop"
command = "hooks/stop.sh"
"#;

/// A project with two hooks, run by the fake harness, which answers `OK`.
fn fixture() -> RunFixture {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let definition = fixture.project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(HOOKS);
    fs::write(&definition, text).expect("write pandra.toml");
    fs::create_dir(fixture.project.join("hooks")).expect("create hooks/");
    for name in ["deny.sh", "stop.sh"] {
        let file = fixture.project.join("hooks").join(name);
        fs::write(&file, "#!/bin/sh\nexit 0\n").expect("write the hook");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    fixture
}

/// The lines of `stderr` about hooks: the `Hooks:` row and the rows of its hooks.
fn hook_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with("Hooks:") || line.contains(" runs hooks/"))
        .collect()
}

#[test]
fn a_run_with_hooks_off_says_so() {
    let fixture = fixture();
    let rows: [(&str, &[&str], &[&str]); 4] = [
        ("off", &["--no-hooks"], &["Hooks:  off (2 not run)"]),
        (
            "off, verbose",
            &["--no-hooks", "-v"],
            &[
                "Hooks:  off (2 not run)",
                "        PreToolUse Bash runs hooks/agents/reviewer/deny.sh",
                "        Stop runs hooks/agents/reviewer/stop.sh",
            ],
        ),
        ("off, quiet", &["--no-hooks", "-q"], &[]),
        ("on", &[], &[]),
    ];
    for (name, flags, want) in rows {
        let out = fixture.pandra(["run", ".", "--prompt", "hi"].iter().chain(flags));
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
        assert_eq!(hook_lines(&text(&out.stderr)), want, "{name}");
    }

    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--no-hooks", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "", "--json");
    let kinds: Vec<Value> = stream(&out.stdout)
        .into_iter()
        .map(|event| event["type"].clone())
        .collect();
    assert!(!kinds.contains(&json!("hooks_off")), "{kinds:?}");

    let session = fixture.sessions()[0]["session_id"]
        .as_str()
        .expect("an ID")
        .to_owned();
    let out = fixture.pandra(["resume", &session, "--prompt", "again", "--no-hooks"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        hook_lines(&text(&out.stderr)),
        ["Hooks:  off (2 not run)"],
        "resume"
    );

    // An agent without hooks has none to turn off.
    let plain = RunFixture::new(&Scenario::answer("OK"));
    let out = plain.pandra(["run", ".", "--prompt", "hi", "--no-hooks"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(hook_lines(&text(&out.stderr)), [""; 0], "no hooks");
}

#[test]
fn the_dry_run_plans_the_hooks() {
    let fixture = fixture();
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = fixture.session_id();
    let rows: [(&str, Vec<&str>, &str, bool); 3] = [
        ("on", vec!["run", "."], "Hooks       on (2)", true),
        (
            "--no-hooks on run",
            vec!["run", ".", "--no-hooks"],
            "Hooks       off (2)                                     --no-hooks",
            false,
        ),
        (
            "--no-hooks on resume",
            vec!["resume", &session, "--no-hooks"],
            "Hooks       off (2)                                     --no-hooks",
            false,
        ),
    ];
    for (name, args, want, on) in rows {
        let dry = |extra: &[&str]| {
            let out = fixture.pandra(
                args.iter()
                    .chain(&["--prompt", "hi", "--dry-run"])
                    .chain(extra),
            );
            assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
            out
        };
        let human = text(&dry(&[]).stdout);
        let row = human.lines().find(|line| line.starts_with("Hooks"));
        assert_eq!(row, Some(want), "{name}: {human}");

        let document = json(&dry(&["--json"]));
        assert_valid("dry-run.schema.json", &document);
        assert_eq!(
            document["plan"]["hooks"]["value"],
            json!({
                "on": on,
                "hooks": [
                    {"event": "PreToolUse", "matcher": "Bash",
                        "runs": "hooks/agents/reviewer/deny.sh", "plugin": null},
                    {"event": "Stop", "matcher": null,
                        "runs": "hooks/agents/reviewer/stop.sh", "plugin": null},
                ],
            }),
            "{name}"
        );
    }
}

/// The two hook rows of `agent inspect`, without and with the `(off)` mark.
const ON: [&str; 2] = [
    "Hooks         PreToolUse Bash runs hooks/agents/reviewer/deny.sh",
    "              Stop runs hooks/agents/reviewer/stop.sh",
];
const OFF: [&str; 2] = [
    "Hooks         (off) PreToolUse Bash runs hooks/agents/reviewer/deny.sh",
    "              (off) Stop runs hooks/agents/reviewer/stop.sh",
];

#[test]
fn agent_inspect_marks_each_hook_off() {
    let fixture = fixture();
    let root = fixture.sandbox.root.path();
    let config = root.join("config/pandra/config.toml");
    fs::create_dir_all(config.parent().expect("a parent")).expect("create the directory");
    let file = root.join("reviewer.agent.tar");
    let file_text = file.to_str().expect("a UTF-8 path").to_owned();
    for args in [
        vec!["build", "-o", &file_text],
        vec!["build", "--name", "rev-a"],
    ] {
        let out = fixture.pandra(&args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    let file_identity = fs::canonicalize(&file).expect("canonicalize");
    let file_identity = file_identity.to_str().expect("a UTF-8 path");
    let project = json(&fixture.pandra(["agent", "inspect", ".", "--json"]));
    let project_identity = project["agent"]["identities"][0]["agent"]
        .as_str()
        .expect("the project's identity");

    let rows = [
        ("no configuration", ".", None, ON),
        (
            "hooks = false in [defaults]",
            ".",
            Some("[defaults]\nhooks = false\n".to_owned()),
            OFF,
        ),
        (
            "the project's own table",
            ".",
            Some(format!("[agents.\"{project_identity}\"]\nhooks = false\n")),
            OFF,
        ),
        (
            "a package file's own table over [defaults]",
            &file_text,
            Some(format!(
                "[defaults]\nhooks = false\n[agents.\"{file_identity}\"]\nhooks = true\n"
            )),
            ON,
        ),
        (
            "a local name's own table",
            "rev-a",
            Some("[agents.rev-a]\nhooks = false\n".to_owned()),
            OFF,
        ),
        (
            "a configuration that cannot be read",
            ".",
            Some("[defaults]\nhooks = \"no\"\n".to_owned()),
            ON,
        ),
    ];
    for (name, reference, written, want) in rows {
        if let Some(written) = written {
            fs::write(&config, written).expect("write the configuration");
        }
        let out = fixture.pandra(["agent", "inspect", reference]);
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
        let stdout = text(&out.stdout);
        let lines: Vec<&str> = stdout
            .lines()
            .skip_while(|line| !line.starts_with("Hooks"))
            .take(2)
            .collect();
        assert_eq!(lines, want, "{name}: {stdout}");
    }

    // A rename leaves the old name's table behind: it names the old name, not the package.
    fs::write(&config, "[agents.rev-a]\nhooks = false\n").expect("write the configuration");
    let out = fixture.pandra(["build", "--name", "rev-b"]);
    assert_eq!(out.status.code(), Some(0), "rename: {}", text(&out.stderr));
    let out = fixture.pandra(["agent", "inspect", "rev-b"]);
    assert_eq!(out.status.code(), Some(0), "rev-b: {}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout
        .lines()
        .skip_while(|line| !line.starts_with("Hooks"))
        .take(2)
        .collect();
    assert_eq!(lines, ON, "the renamed agent: {stdout}");
}
