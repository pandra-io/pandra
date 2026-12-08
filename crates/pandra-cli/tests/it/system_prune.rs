//! `pandra system prune` as a command: its confirmation without a terminal, `--yes`, the JSON
//! document, and the exit code of a failed removal.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pandra_test_support::Scenario;

use crate::common::{Sandbox, assert_valid, json, text};
use crate::runs::RunFixture;

/// A sandbox whose data directory holds a package removal that a crash left in `tmp/`.
fn with_leftover() -> (Sandbox, PathBuf) {
    let sandbox = Sandbox::new();
    let leftover = plant_leftover(&sandbox);
    (sandbox, leftover)
}

/// Plants in `sandbox`'s data directory a package removal that a crash left in `tmp/`.
fn plant_leftover(sandbox: &Sandbox) -> PathBuf {
    let leftover = sandbox.root.path().join("data/pandra/tmp/remove-1-0");
    fs::create_dir_all(&leftover).expect("create a leftover");
    // Large enough that the report rounds it to KiB.
    fs::write(leftover.join("agent.json"), [b' '; 4101]).expect("write a file");
    leftover
}

#[test]
fn yes_skips_the_question() {
    let (sandbox, leftover) = with_leftover();
    let project = sandbox.project("any");

    let out = sandbox.pandra(&project, ["system", "prune", "--yes"], &[]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!leftover.exists());
    assert_eq!(text(&out.stdout), "Removed 1 leftover\nReclaimed 4.0 KiB\n");
}

#[test]
fn no_terminal_and_no_yes_removes_nothing() {
    let (sandbox, leftover) = with_leftover();
    let project = sandbox.project("any");

    let out = sandbox.pandra(&project, ["system", "prune", "--sessions", "--json"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let error = json(&out);
    assert_eq!(error["error"]["code"], "confirmation_required", "{error}");
    assert_eq!(
        error["error"]["remediation"][0]["command"], "pandra system prune --sessions --yes",
        "{error}"
    );
    assert!(leftover.is_dir(), "nothing is removed");
}

#[test]
fn a_refusal_leaves_a_fresh_data_directory_without_sessions() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("any");
    let sessions = sandbox.root.path().join("data/pandra/sessions");
    assert!(!sessions.exists(), "a fresh data directory");

    let out = sandbox.pandra(&project, ["system", "prune", "--json"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "confirmation_required");
    assert!(!sessions.exists(), "the refusal created the session store");
}

#[test]
fn the_document_matches_its_schema() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    plant_leftover(&fixture.sandbox);

    let out = fixture.pandra(["system", "prune", "--yes", "--json"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("system-prune.schema.json", &document);
    assert_eq!(document["removed"]["leftovers"], 1, "{document}");
    assert_eq!(
        document["sessions_kept"],
        serde_json::json!({
            "sessions": 1,
            "remediation": [{
                "command": "pandra system prune --sessions",
                "needs_user": true,
                "description": "remove it too",
            }],
        }),
        "{document}"
    );
}

#[test]
fn a_failed_removal_exits_1() {
    let (sandbox, _) = with_leftover();
    // A source that cannot be removed as a file.
    let blocked = sandbox
        .root
        .path()
        .join("data/pandra/sources/sha256")
        .join("1".repeat(64));
    fs::create_dir_all(&blocked).expect("create a directory in its place");
    let project = sandbox.project("any");

    let out = sandbox.pandra(&project, ["system", "prune", "--yes"], &[]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("Removed 1 leftover\n"),
        "what was removed is shown first: {}",
        text(&out.stdout)
    );
    assert!(
        text(&out.stderr).starts_with("error: 1 entry could not be removed"),
        "{}",
        text(&out.stderr)
    );
}

/// A sandbox whose data directory holds a VM disk two days old that no session names.
fn with_old_disk() -> (Sandbox, PathBuf) {
    let sandbox = Sandbox::new();
    let disk = sandbox
        .root
        .path()
        .join("data/pandra/vm/disks/0123456789abcdef0123456789abcdef");
    fs::create_dir_all(&disk).expect("create a disk");
    fs::write(disk.join("disk.img"), [7; 4096]).expect("write the disk");
    // Older than the day a fresh disk is kept.
    let two_days_ago = SystemTime::now() - Duration::from_hours(48);
    fs::File::open(&disk)
        .and_then(|dir| dir.set_modified(two_days_ago))
        .expect("age the disk");
    (sandbox, disk)
}

/// Makes a sandbox holding one entry prune removes, and gives the entry's path.
type Planted = fn() -> (Sandbox, PathBuf);

/// A sandbox whose cache directory holds the uv environment of a bundled server's code that no
/// session's package carries.
fn with_mcp_environment() -> (Sandbox, PathBuf) {
    let sandbox = Sandbox::new();
    let environment = sandbox.root.path().join(
        "cache/pandra/mcp-uv/0000000000000000000000000000000000000000000000000000000000000001",
    );
    fs::create_dir_all(&environment).expect("create an environment");
    fs::write(environment.join("pyvenv.cfg"), [7; 4096]).expect("write the environment");
    (sandbox, environment)
}

#[test]
fn removed_kinds_are_reported() {
    let rows: [(&str, Planted, &str); 2] = [
        ("vm_parts", with_old_disk, "Removed 1 VM part"),
        (
            "mcp_environments",
            with_mcp_environment,
            "Removed 1 MCP server environment",
        ),
    ];
    for (kind, planted, line) in rows {
        let (sandbox, entry) = planted();
        let project = sandbox.project("any");
        let out = sandbox.pandra(&project, ["system", "prune", "--yes"], &[]);
        assert_eq!(out.status.code(), Some(0), "{kind}: {}", text(&out.stderr));
        assert!(!entry.exists(), "{kind}");
        assert_eq!(
            text(&out.stdout),
            format!("{line}\nReclaimed 4.0 KiB\n"),
            "{kind}"
        );

        let (sandbox, _) = planted();
        let project = sandbox.project("any");
        let out = sandbox.pandra(&project, ["system", "prune", "--yes", "--json"], &[]);
        assert_eq!(out.status.code(), Some(0), "{kind}: {}", text(&out.stderr));
        let document = json(&out);
        assert_valid("system-prune.schema.json", &document);
        assert_eq!(document["removed"][kind], 1, "{document}");
    }
}

#[test]
fn the_report_gives_the_step_that_removes_the_kept_sessions() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    for _ in 0..2 {
        let out = fixture.pandra(["run", ".", "--prompt", "x"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    // A path that needs quoting, so the step shows how it is copied.
    let config = fixture.sandbox.root.path().join("my config.toml");
    fs::write(&config, "").expect("write the configuration");
    let config = config.to_str().expect("a UTF-8 path");

    let out = fixture.pandra(["--config-file", config, "system", "prune", "--yes"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = fixture.normalize(&text(&out.stdout));
    let hint = "Kept 2 sessions\n  To remove them too:\n    pandra --config-file '<root>/my config.toml' system prune --sessions\n";
    assert!(stdout.ends_with(hint), "{stdout}");
    assert_eq!(fixture.sessions().len(), 2, "only --sessions removes them");
    let step = text(&out.stdout)
        .lines()
        .last()
        .expect("the step")
        .to_owned();
    let mut words = shlex::split(&step).expect("the step reads as shell words");
    assert_eq!(words.remove(0), "pandra", "{step}");
    // Nobody can answer the confirmation here; the step's own remediation adds `--yes`.
    words.push("--yes".to_owned());
    let out = fixture.pandra(&words);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(fixture.sessions(), Vec::<serde_json::Value>::new());
}
