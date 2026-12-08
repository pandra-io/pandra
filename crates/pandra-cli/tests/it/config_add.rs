//! Black-box tests of `config add` and `config remove`.

use std::fs;

use crate::common;

use common::{Sandbox, assert_valid, json, text};

/// `config add` and `config remove`: what they print and write, `--json` against the schema, a
/// value after `--`, the usage errors, and the `config add` step `config set` prints, run as
/// printed.
#[test]
#[expect(clippy::too_many_lines, reason = "one journey through both commands")]
fn config_add_and_remove() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = sandbox.root.path().join("config/pandra/config.toml");
    let run = |args: &[&str]| sandbox.pandra(dir, args, &[]);
    let ok = |args: &[&str]| {
        let out = run(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        text(&out.stderr)
    };

    assert_eq!(
        ok(&[
            "config",
            "add",
            "policy.allow-hosts",
            "a.test",
            "b.test:8443"
        ]),
        "set policy.allow-hosts = [\"a.test\", \"b.test:8443\"]\n"
    );
    let out = run(&["config", "add", "policy.allow-hosts", "c.test", "--json"]);
    assert_valid("config-write.schema.json", &json(&out));
    ok(&[
        "config",
        "target",
        "set",
        "work",
        "--harness",
        "claude-code",
    ]);
    ok(&[
        "config",
        "add",
        "--target",
        "work",
        "args",
        "--",
        "--add-dir",
        "/a",
    ]);
    // An agent's settings name an agent the store holds: a local name, built here.
    let project = sandbox.project("r");
    for args in [["init"], ["build"]] {
        let out = sandbox.pandra(&project, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    ok(&["config", "add", "--agent", "r", "vm.ports", "3000"]);
    assert_eq!(
        ok(&["config", "remove", "--agent", "r", "vm.ports", "3000:3000"]),
        "agents.r.vm.ports unchanged\n"
    );
    assert_eq!(
        ok(&["config", "remove", "--agent", "r", "vm.ports", "3000"]),
        "unset agents.r.vm.ports\n"
    );
    let written = fs::read_to_string(&file).expect("the file");
    assert!(
        written.contains("allow-hosts = [\"a.test\", \"b.test:8443\", \"c.test\"]"),
        "{written}"
    );
    assert!(
        written.contains("args = [\"--add-dir\", \"/a\"]"),
        "{written}"
    );

    for args in [
        &["config", "add", "policy.allow-hosts"][..],
        &[
            "config", "add", "--agent", "a", "--target", "work", "args", "x",
        ],
    ] {
        assert_eq!(run(args).status.code(), Some(2), "{args:?}");
    }

    let rows: [(&[&str], &str); 2] = [
        (
            &["config", "set", "policy.allow-hosts", "d.test"],
            "pandra config add policy.allow-hosts d.test",
        ),
        (
            &["config", "set", "--target", "work", "args", "--add-dir"],
            "pandra config add --target work args -- --add-dir",
        ),
    ];
    for (args, step) in rows {
        let out = run(args);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.lines().any(|line| line == format!("    {step}")),
            "{stderr}"
        );
        let printed = common::printed_step(&stderr, "To add the value to it:");
        let out = sandbox.pandra(dir, &printed, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{printed:?}: {}",
            text(&out.stderr)
        );
    }
    let written = fs::read_to_string(&file).expect("the file");
    assert!(written.contains("\"c.test\", \"d.test\"]"), "{written}");
    assert!(
        written.contains("args = [\"--add-dir\", \"/a\", \"--add-dir\"]"),
        "{written}"
    );
}
