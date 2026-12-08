//! `pandra config target unuse` on the command line: what it prints.

use std::fs;

use crate::common;

use common::{Sandbox, assert_valid, json, text};

#[test]
fn target_unuse_prints_what_it_removed() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    let file = dir.join("config/pandra/config.toml");
    let write = || {
        fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
        fs::write(
            &file,
            "[defaults]\ntarget = \"cc\"\n\n[targets.cc]\nharness = \"claude-code\"\n\n\
             [agents.\"ghcr.io/acme/reviewer\"]\ntarget = \"cc\"\n\n\
             [agents.\"ghcr.io/acme/b\"]\ntarget = \"cc\"\n",
        )
        .expect("write the configuration");
    };
    let unuse = |args: &[&str]| {
        let out = sandbox.pandra(dir, ["config", "target", "unuse"].iter().chain(args), &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        out
    };
    write();
    for (args, stderr) in [
        (&[][..], "removed defaults.target = \"cc\"\n"),
        (&[], "defaults.target is not set\n"),
        (
            &["--agent", "ghcr.io/acme/b"],
            "removed agents.\"ghcr.io/acme/b\".target = \"cc\"\n",
        ),
        (
            &["--agent", "ghcr.io/acme/b"],
            "agents.\"ghcr.io/acme/b\".target is not set\n",
        ),
    ] {
        let out = unuse(args);
        assert_eq!(
            (text(&out.stdout).as_str(), text(&out.stderr).as_str()),
            ("", stderr),
            "{args:?}"
        );
    }

    write();
    for (args, document) in [
        (
            &["--json"][..],
            serde_json::json!({"schema_version": "1.0", "agent": null, "removed": "cc", "warnings": []}),
        ),
        (
            &["--json"],
            serde_json::json!({"schema_version": "1.0", "agent": null, "removed": null, "warnings": []}),
        ),
        (
            &["--agent", "ghcr.io/acme/reviewer", "--json"],
            serde_json::json!({"schema_version": "1.0", "agent": "ghcr.io/acme/reviewer", "removed": "cc", "warnings": []}),
        ),
    ] {
        let out = unuse(args);
        assert_eq!(text(&out.stderr), "", "{args:?}");
        let shown = json(&out);
        assert_valid("target-unuse.schema.json", &shown);
        assert_eq!(shown, document, "{args:?}");
    }
}
