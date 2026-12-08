use std::io;
use std::path::Path;

use pandra_protocol::{IssueCode, PermissionMode, RunId};
use pandra_state::Sessions;
use pandra_state::testing::run_record;
use pandra_test_support::{TempDir, hermetic_env};
use rustix::io::Errno;
use serde_json::json;

use super::sandboxed;
use crate::Context;
use crate::testing::ContextBuilder;

/// A context in `temp` with `extra` in its environment.
fn context(temp: &TempDir, extra: &[(&str, &str)]) -> Context {
    ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .vars(extra.iter().copied())
        .build()
        .expect("HOME is set")
}

#[test]
fn a_nested_run_types_every_refusal_and_a_top_level_one_only_erofs_and_eperm() {
    let temp = TempDir::new();
    let path = Path::new("/data/pandra/run/a.sock");
    let typed = Some(IssueCode::HarnessSandboxed);
    // (case, error, its code in a nested run, its code in a top-level run)
    let errors = [
        ("read-only", io::Error::from(Errno::ROFS), typed, typed),
        ("EPERM", io::Error::from(Errno::PERM), typed, typed),
        ("EACCES", io::Error::from(Errno::ACCESS), typed, None),
        (
            "denied",
            io::Error::from(io::ErrorKind::PermissionDenied),
            typed,
            None,
        ),
        ("in use", io::Error::from(Errno::ADDRINUSE), None, None),
    ];
    let parent = format!("{:032x}", 7);
    let nested = context(&temp, &[("PANDRA_RUN_ID", &parent)]);
    let top_level = context(&temp, &[]);
    for (case, error, in_nested, in_top_level) in &errors {
        for call in [Some("bind"), None] {
            let code = |cx| sandboxed(cx, error, path, call).map(|issue| issue.code);
            assert_eq!(code(&nested), *in_nested, "{case}, {call:?}, nested");
            assert_eq!(
                code(&top_level),
                *in_top_level,
                "{case}, {call:?}, top level"
            );
        }
    }
    let eperm = io::Error::from(Errno::PERM);
    let issue = sandboxed(&nested, &eperm, path, Some("bind")).expect("nested");
    assert_eq!(
        issue.details,
        Some(json!({"call": "bind", "path": "/data/pandra/run/a.sock"}))
    );
    let issue = sandboxed(&top_level, &eperm, path, None).expect("top level");
    assert_eq!(
        issue.message,
        format!(
            "cannot write Pandra's data directory /data/pandra/run/a.sock: {eperm}; if this command runs inside an agent's sandbox, run it again with the sandbox's escalation or outside the sandbox"
        )
    );
    assert_eq!(
        issue.details,
        Some(json!({"path": "/data/pandra/run/a.sock"}))
    );
}

/// The record of run `id` in `cx`'s data directory, in the permission mode `mode`.
fn write_parent(cx: &Context, id: RunId, mode: PermissionMode) {
    let mut record = run_record(id);
    record.effective.permission_mode = Some(mode);
    let sessions = Sessions::open(cx.dirs()).expect("opens");
    sessions.write_run(&record).expect("writes");
}

#[test]
fn a_read_only_caller_is_not_told_to_escalate() {
    let escalate = "a nested run cannot bind a Unix socket at /data/pandra/run/a.sock inside the \
                    harness's sandbox; run the command again with the harness's sandbox escalation";
    let outside = "a nested run cannot bind a Unix socket at /data/pandra/run/a.sock inside the \
                   harness's sandbox; the calling agent runs in the `read-only` permission mode, \
                   which starts no nested runs, so the command is the user's to run outside the \
                   agent";
    let rows = [
        ("read-only", Some(PermissionMode::ReadOnly), outside),
        ("auto", Some(PermissionMode::Auto), escalate),
        ("bypass", Some(PermissionMode::Bypass), escalate),
        ("no record", None, escalate),
    ];
    let path = Path::new("/data/pandra/run/a.sock");
    let error = io::Error::from(io::ErrorKind::ReadOnlyFilesystem);
    let parent: RunId = format!("{:032x}", 7).parse().expect("32 hex digits");
    for (case, mode, message) in rows {
        let temp = TempDir::new();
        let cx = context(&temp, &[("PANDRA_RUN_ID", &parent.to_string())]);
        if let Some(mode) = mode {
            write_parent(&cx, parent, mode);
        }
        let issue = sandboxed(&cx, &error, path, Some("bind")).expect(case);
        assert_eq!(issue.message, message, "{case}");
    }
}
