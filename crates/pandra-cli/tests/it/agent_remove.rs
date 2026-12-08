//! `pandra agent remove`: what it shows of a partial removal, and the settings the removal of an
//! agent's last name leaves.

use std::fs;

use serde_json::Value;

use crate::agent::{digest_in, reviewer};
use crate::common::{Sandbox, json, ok, text};

#[test]
fn a_partial_remove_lists_what_it_removed_before_the_error() {
    let sandbox = Sandbox::new();
    let dir = reviewer(&sandbox);
    let out = sandbox.pandra(&dir, ["build", "-o", "r.agent.tar"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let copy = digest_in(&text(&out.stdout)).to_owned();
    // The built `reviewer` is another package than the loaded `copy`, whose approval goes.
    fs::write(dir.join("instructions.md"), "Be thorough.\n").expect("edit the instructions");
    let out = sandbox.pandra(&dir, ["build", "-o", "d.agent.tar"], &[]);
    let digest = digest_in(&text(&out.stdout)).to_owned();
    let setup = |sandbox: &Sandbox| {
        for args in [
            &["build"][..],
            &["agent", "load", "r.agent.tar", "--name", "copy"],
            &["agent", "trust", "copy"],
        ] {
            let out = sandbox.pandra(&dir, args, &[]);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{args:?}: {}",
                text(&out.stderr)
            );
        }
    };
    setup(&sandbox);

    let out = sandbox.pandra(
        &dir,
        ["agent", "remove", "copy", "reviewer", "missing"],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stdout),
        format!(
            "Removed reviewer 0.1.0\n  Reference:  copy\n  Digest:     {copy} (package deleted)\n\n\
             Removed the approval\n  Digest:  {copy}\n\n\
             Removed reviewer 0.1.0\n  Reference:  reviewer\n  Digest:     {digest} (package deleted)\n"
        )
    );
    assert!(
        text(&out.stderr).starts_with("error: "),
        "{}",
        text(&out.stderr)
    );
    let out = sandbox.pandra(&dir, ["agent", "untrust", &copy, "--json"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json(&out)["error"]["code"], "approval_not_found");

    setup(&sandbox);
    let out = sandbox.pandra(
        &dir,
        ["agent", "remove", "copy", "reviewer", "missing", "--json"],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    let document = json(&out);
    let removed = &document["error"]["details"]["removed"];
    assert_eq!(
        removed[0]["approval_removed"]["kind"],
        Value::from("digest")
    );
    assert_eq!(removed[1].get("approval_removed"), Some(&Value::Null));
}

/// `agent remove` of an agent's last name says where its settings stay and how to remove them,
/// and the step runs as printed; the JSON document holds only what was removed.
#[test]
fn remove_names_the_settings_it_leaves() {
    let sandbox = Sandbox::new();
    let project = reviewer(&sandbox);
    let config = sandbox.root.path().join("config/pandra/config.toml");
    let setup: [&[&str]; 3] = [
        &["build", "--name", "notes"],
        &[
            "config",
            "target",
            "set",
            "work",
            "--harness",
            "claude-code",
        ],
        &["config", "target", "use", "work", "--agent", "notes"],
    ];
    for args in setup {
        ok(&sandbox.pandra(&project, args, &[]));
    }

    let removed = ok(&sandbox.pandra(&project, ["agent", "remove", "notes"], &[]));

    assert!(
        removed.ends_with(
            "\n\nIts settings stay in config.toml.\nTo remove them:\n  pandra config unset agents.notes\n"
        ),
        "{removed}"
    );
    let out = sandbox.pandra(&project, ["config", "unset", "agents.notes"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let file = fs::read_to_string(&config).expect("read the configuration");
    assert!(!file.contains("agents"), "{file}");

    // The JSON document keeps its keys while the settings stay.
    ok(&sandbox.pandra(&project, ["build", "--name", "notes"], &[]));
    ok(&sandbox.pandra(
        &project,
        ["config", "target", "use", "work", "--agent", "notes"],
        &[],
    ));
    let document = json(&sandbox.pandra(&project, ["--json", "agent", "remove", "notes"], &[]));
    let keys: Vec<&String> = document.as_object().expect("an object").keys().collect();
    assert_eq!(keys, ["removed", "schema_version", "warnings"]);

    // An agent that removes it cannot change the configuration, so the step is the user's.
    ok(&sandbox.pandra(&project, ["build", "--name", "notes"], &[]));
    let removed = ok(&sandbox.pandra(
        &project,
        ["agent", "remove", "notes"],
        &[("PANDRA_RUN_ID", "run-x")],
    ));
    assert!(
        removed.ends_with(
            "\n\nIts settings stay in config.toml.\nAsk the user to remove them:\n  pandra config unset agents.notes\n"
        ),
        "{removed}"
    );
}
