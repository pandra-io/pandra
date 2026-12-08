//! Black-box tests of the VM backend's flags of `pandra run`, `resume`, and `guild sync` that
//! refuse a value or a host session before anything runs.

use pandra_test_support::Scenario;

use crate::common;
use crate::runs;

use common::{Sandbox, text};
use runs::{RunFixture, stream};

/// The scenario's answer.
const ANSWER: &str = "OK";

/// A refused `--backend` (of `run` and `guild sync`), `--cpus`, `--memory`, `--network-preset`,
/// `--allow-host`, or `--publish` is a usage error that names the value escaped;
/// `--cpus 0` is refused by its minimum, and a host port published twice before a detached run
/// starts; each error shows the usage of the command given, `guild run` and `quest run` included.
#[test]
fn refused_vm_flags_are_usage_errors() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("app");
    let rows: [(&[&str], &str); 14] = [
        (
            &["run", ".", "--backend", "do\u{1b}cker"],
            r"'do\u{1b}cker'",
        ),
        (
            &["guild", "sync", "--backend", "v\u{1b}m"],
            r"'v\u{1b}m' for '--backend <host|vm>'",
        ),
        (&["run", ".", "--cpus", "0"], "'0' for '--cpus <N>'"),
        (
            &["run", ".", "--cpus", "0\u{1b}"],
            r"'0\u{1b}' for '--cpus <N>'",
        ),
        (
            &["resume", "--cpus", "t\u{1b}wo"],
            r"'t\u{1b}wo' for '--cpus <N>'",
        ),
        (
            &["run", ".", "--memory", "8\u{1b}G"],
            r"'8\u{1b}G' for '--memory <SIZE>'",
        ),
        (
            &["run", ".", "--network-preset", "wi\u{1b}de"],
            r"'wi\u{1b}de' for '--network-preset <PRESET>'",
        ),
        (
            &["resume", "--allow-host", "*"],
            "'*' for '--allow-host <HOST[:PORT]>'",
        ),
        (
            &["run", ".", "--allow-host", "\u{1b}.com"],
            r"'\u{1b}.com' for '--allow-host <HOST[:PORT]>'",
        ),
        (
            &["run", ".", "-p", "0"],
            "'0' for '--publish <[HOST_PORT:]GUEST_PORT>'",
        ),
        // The command's usage, which only the argument check shows, never the detached owner.
        (
            &["run", ".", "--detach", "-p", "3000:1", "-p", "3000:2"],
            "publish each host port once\n\nUsage: pandra run ",
        ),
        (
            &["resume", "--detach", "-p", "3000:1", "-p", "3000:2"],
            "publish each host port once\n\nUsage: pandra resume ",
        ),
        (
            &["guild", "run", "notes", "-p", "3000:1", "-p", "3000:2"],
            "publish each host port once\n\nUsage: pandra guild run ",
        ),
        // A usage error of a command two words deep names that command.
        (
            &["quest", "run", "review", "--events", "activity"],
            "requires --json\n\nUsage: pandra quest run ",
        ),
    ];
    for (args, named) in rows {
        let out = sandbox.pandra(&dir, args, &[]);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(named), "{args:?}: {stderr}");
    }
}

/// `resume` hands its network flags to the run: on a session that runs on the host, each is the
/// usage error that names it.
#[test]
fn resume_takes_the_network_flags() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra(["run", ".", "--prompt", "x", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = stream(&out.stdout).pop().expect("a result")["session_id"]
        .as_str()
        .expect("a session")
        .to_owned();
    let rows: [(&[&str], &str); 3] = [
        (&["--network-preset", "open"], "--network-preset"),
        (&["--allow-host", "a.test"], "--allow-host"),
        (&["-p", "3000"], "--publish"),
    ];
    for (flags, named) in rows {
        let out = fixture.pandra(
            ["resume", session.as_str(), "--prompt", "again"]
                .into_iter()
                .chain(flags.iter().copied()),
        );
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{flags:?}: {stderr}");
        assert!(
            stderr.contains(&format!("{named} needs the vm backend")),
            "{flags:?}: {stderr}"
        );
    }
}

/// A refused `--env` is a usage error that names the variable and never the value, which can be
/// a credential: a name that is not one, and a value that is not UTF-8, which is refused rather
/// than changed.
#[test]
fn a_refused_env_flag_shows_no_value() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let sandbox = Sandbox::new();
    let dir = sandbox.project("app");
    let mut not_utf8 = b"TOKEN=s3cr3t-".to_vec();
    not_utf8.push(0xff);
    let rows = [
        (
            OsString::from("1BAD=s3cr3t-9a1f"),
            "invalid name '1BAD' for '--env <NAME[=VALUE]>': expected NAME or NAME=VALUE",
        ),
        (
            OsString::from_vec(not_utf8),
            "the value of TOKEN for '--env <NAME[=VALUE]>' is not UTF-8",
        ),
    ];
    for (value, named) in rows {
        let args = [OsString::from("run"), ".".into(), "--env".into(), value];
        let out = sandbox.pandra(&dir, &args, &[]);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{named}: {stderr}");
        assert!(stderr.contains(named), "{named}: {stderr}");
        assert!(!stderr.contains("s3cr3t"), "{named}: {stderr}");
    }
}
