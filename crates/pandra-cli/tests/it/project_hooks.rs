//! `pandra add --hook` and `pandra remove --hook` on the command line.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use crate::common;

use common::{Sandbox, assert_valid, json, text};

#[test]
fn add_hook_on_the_command_line() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    fs::write(dir.join("pandra.toml"), "name = \"agent\"\n").expect("write pandra.toml");
    fs::create_dir(dir.join("hooks")).expect("hooks/");
    let file = dir.join("hooks/format.sh");
    fs::write(&file, "#!/bin/sh\n").expect("write the hook");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("mode");
    let add = [
        "add",
        "--hook",
        "hooks/format.sh",
        "--event",
        "PostToolUse",
        "--matcher",
        "Edit|Write",
        "--timeout",
        "30",
    ];

    let out = sandbox.pandra(&dir, add, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let printed = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(
        printed.contains("hook PostToolUse Edit|Write runs hooks/format.sh"),
        "{printed}"
    );

    let out = sandbox.pandra(&dir, add.into_iter().chain(["--json"]), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("add.schema.json", &document);
    assert_eq!(document["unchanged"][0]["component"], "hook");

    let out = sandbox.pandra(&dir, ["add", "--event", "Stop"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));

    let out = sandbox.pandra(
        &dir,
        [
            "add",
            "--hook",
            "hooks/format.sh",
            "--event",
            "Notification",
            "--json",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "usage_error");

    let out = sandbox.pandra(&dir, ["remove", "--hook", "hooks/format.sh", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("remove-components.schema.json", &document);
    assert_eq!(document["removed"][0]["component"], "hook");
    assert_eq!(
        fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml"),
        "name = \"agent\"\n"
    );
}
