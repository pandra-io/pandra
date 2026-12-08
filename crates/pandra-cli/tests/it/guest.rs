//! The binary inside a Pandra VM: the commands a guest refuses, the ones it runs, and the
//! internal mode of process 1.

use std::process::Output;

use serde_json::Value;

use crate::common::{Sandbox, text};

/// Runs `pandra` with `args` as a guest process does, with a configuration file that does not
/// exist, so a command that read the configuration would fail with `configuration_not_found`.
fn in_guest(args: &[&str]) -> Output {
    let sandbox = Sandbox::new();
    sandbox.pandra(
        sandbox.root.path(),
        args,
        &[
            ("PANDRA_GUEST", "1"),
            ("PANDRA_CONFIG_FILE", "/nonexistent/pandra.toml"),
        ],
    )
}

#[test]
fn other_commands_are_refused() {
    let rows: [&[&str]; 4] = [
        &["run", "reviewer"],
        &["resume", "--last"],
        &["ps"],
        &["config", "show"],
    ];
    for args in rows {
        let out = in_guest(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(text(&out.stdout), "", "{args:?}: nothing on stdout");
        assert_eq!(
            text(&out.stderr),
            "error: this command is not available in a microVM guest, because a run in a VM \
             cannot start other agents; ask the user to run it on the host\n",
            "{args:?}"
        );

        let json = in_guest(&[args, &["--json"]].concat());
        assert_eq!(json.status.code(), Some(1), "{args:?} --json");
        let document: Value = serde_json::from_slice(&json.stdout).expect("an error document");
        assert_eq!(
            document["error"]["code"], "not_available_in_vm",
            "{args:?} --json"
        );
    }
}

#[test]
fn skill_and_version_run() {
    let rows: [&[&str]; 3] = [&["version"], &["--version"], &["skill"]];
    for args in rows {
        let out = in_guest(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_ne!(text(&out.stdout), "", "{args:?} prints");
    }
}

#[test]
fn the_internal_mode_takes_only_init() {
    let usage = "error: __guest is an internal mode of the Pandra VM guest\n";
    #[cfg(target_os = "linux")]
    let init = "error: __guest init runs only as process 1 of a Pandra VM\n";
    #[cfg(not(target_os = "linux"))]
    let init = usage;
    let rows: [(&[&str], &str); 3] = [
        (&["__guest"], usage),
        (&["__guest", "bogus"], usage),
        (&["__guest", "init"], init),
    ];
    for (args, line) in rows {
        let sandbox = Sandbox::new();
        let out = sandbox.pandra(sandbox.root.path(), args, &[]);
        assert_eq!(
            (out.status.code(), text(&out.stdout), text(&out.stderr)),
            (Some(2), String::new(), line.to_owned()),
            "{args:?}"
        );
    }
}
