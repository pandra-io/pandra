//! Black-box tests of the `pandra` binary: version output, help, and usage errors.

use std::ffi::OsStr;
use std::process::Output;

use serde_json::Value;

use crate::common::{Sandbox, assert_valid};

/// Runs the `pandra` binary with `args` and waits for its output.
fn pandra<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(args: I) -> Output {
    let sandbox = Sandbox::new();
    sandbox.pandra(sandbox.root.path(), args, &[])
}

fn run_json(args: &[&str]) -> Value {
    let out = pandra(args);
    assert!(out.status.success(), "{args:?}: {:?}", out.status);
    serde_json::from_slice(&out.stdout).expect("stdout is one JSON document")
}

#[test]
fn version_prints_one_line() {
    let out = pandra(["version"]);
    assert!(out.status.success(), "{:?}", out.status);
    let stdout = String::from_utf8(out.stdout).unwrap();
    // The unit tests of the output module own the format; this checks what the binary passes it.
    let prefix = concat!("pandra ", env!("CARGO_PKG_VERSION"), " (");
    let suffix = concat!(env!("PANDRA_BUILD_TARGET"), ")\n");
    assert!(
        stdout.starts_with(prefix) && stdout.ends_with(suffix),
        "{stdout}"
    );
}

#[test]
fn usage_errors_are_exit_2_and_json_only_when_asked() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let non_utf8 = OsString::from_vec(vec![0xff]);
    let cases: Vec<(Vec<OsString>, bool)> = vec![
        (vec!["--json".into(), "no-such-command".into()], true),
        (vec!["no-such-command".into(), "--json".into()], true),
        (vec!["no-such-command".into()], false),
        (vec!["--json".into()], true),
        (vec!["--".into(), "--json".into()], false),
        (vec!["--json".into(), non_utf8], true),
    ];
    for (args, json) in cases {
        let out = pandra(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let (stdout, stderr) = (&out.stdout, &out.stderr);
        if json {
            let v: Value = serde_json::from_slice(stdout)
                .unwrap_or_else(|_| panic!("{args:?}: stdout is not JSON"));
            assert_eq!(v["error"]["code"], "usage_error", "{args:?}");
            assert_eq!(v["error"]["origin"], "pandra", "{args:?}");
            assert_eq!(v["error"]["issues"], serde_json::json!([]), "{args:?}");
            assert!(
                !v["error"]["message"].as_str().unwrap_or("").contains('\n'),
                "{args:?}: one-line message"
            );
            assert_valid("error.schema.json", &v);
            assert!(stderr.is_empty(), "{args:?}");
        } else {
            assert!(stdout.is_empty(), "{args:?}");
            assert!(!stderr.is_empty(), "{args:?}");
        }
    }
}

#[test]
fn help_and_version_flags_succeed() {
    let out = pandra(["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage:"));
    let out = pandra(["-V"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("pandra "));
    let v = run_json(&["--json", "--version"]);
    assert_eq!(v["schema_version"], "1.0");
}

#[test]
fn json_output_matches_the_published_schemas() {
    let v = run_json(&["version", "--json"]);
    assert_valid("version.schema.json", &v);
}

/// Rust's standard library treats a bad stdout descriptor (such as a read-only file) as success, so
/// the only portable way to make a write fail is a full device, which exists on Linux only.
#[cfg(target_os = "linux")]
#[test]
fn undeliverable_output_exits_1() {
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let sandbox = Sandbox::new();
    let out = sandbox
        .command(sandbox.root.path(), ["version", "--json"], &[])
        .stdout(std::process::Stdio::from(full))
        .output()
        .expect("run pandra");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("pandra: cannot write output: "),
        "{stderr}"
    );
}
