//! `cargo xtask stores`: the ignored tests of pandra-secrets against the real stores.

use std::fs;
use std::process::{Command, Stdio};

use crate::{Step, cargo, exit_status, run, say, workspace_root};

/// The scripts that start and stop the real stores, relative to the workspace root.
const STORES_SCRIPTS: &str = "crates/pandra-secrets/tests/stores";

/// The fake tool that plays `op` and `bw` in the ignored tests that read through the real fnox,
/// built before the stores start.
const STORES_BUILD: Step = Step {
    args: &[
        "build",
        "--locked",
        "-p",
        "pandra-test-support",
        "--bin",
        "pandra-fake-tool",
    ],
    env: &[],
};

/// Builds the fake tool, starts the real stores, runs the ignored tests of pandra-secrets with the variables the start
/// script wrote and `PANDRA_TEST_STORES` naming its directory, and stops the stores whatever the
/// tests did. A store that cannot start fails the command: these tests are never skipped.
pub(crate) fn stores() -> Result<(), u8> {
    run(&STORES_BUILD, &[])?;
    let root = workspace_root();
    let dir = root
        .join("target")
        .join(format!("stores-{}", std::process::id()));
    let script = |name: &str| root.join(STORES_SCRIPTS).join(name);
    say(&format!(
        "$ {} {}",
        script("start").display(),
        dir.display()
    ));
    let started = exit_status(
        Command::new(script("start"))
            .arg(&dir)
            .stdin(Stdio::null())
            .status(),
        "the start script",
    );
    let tested = started.and_then(|()| {
        let vars = fs::read_to_string(dir.join("env")).map_err(|error| {
            say(&format!(
                "xtask: cannot read what the stores wrote: {error}"
            ));
            1
        })?;
        let vars = vars.lines().filter_map(|line| line.split_once('='));
        say("$ cargo test --locked -p pandra-secrets -- --ignored");
        exit_status(
            Command::new(cargo())
                .args([
                    "test",
                    "--locked",
                    "-p",
                    "pandra-secrets",
                    "--",
                    "--ignored",
                ])
                .envs(vars)
                .env("PANDRA_TEST_STORES", &dir)
                .current_dir(root)
                .status(),
            "cargo",
        )
    });
    // Stopped also after a start that failed part way, which leaves what it started.
    let stopped = if dir.join("env").is_file() {
        exit_status(
            Command::new(script("stop"))
                .arg(&dir)
                .stdin(Stdio::null())
                .status(),
            "the stop script",
        )
    } else {
        Ok(())
    };
    tested.and(stopped)
}
