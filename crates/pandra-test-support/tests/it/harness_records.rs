//! `HarnessFixture::invocations` reads the record file while a fake harness may be appending to
//! it, so a record counts only once its line ends.

use std::collections::BTreeMap;
use std::fs;

use pandra_test_support::{HarnessFixture, Invocation, RECORD_SUFFIX, Record, Scenario, TempDir};

fn start(pid: i32) -> String {
    let invocation = Invocation {
        argv: vec!["claude".to_owned(), "-p".to_owned()],
        cwd: "/".into(),
        env: BTreeMap::new(),
        stdin: Vec::new(),
        pgid: pid,
        sid: pid,
        has_tty: false,
        pid,
    };
    serde_json::to_string(&Record::Start(invocation)).expect("a record is JSON")
}

#[test]
fn a_record_still_being_written_is_not_read_yet() {
    let dir = TempDir::new();
    let harness = HarnessFixture::install(dir.path(), &Scenario::answer("done"));
    let second = start(2);
    let record = dir.path().join(format!("claude{RECORD_SUFFIX}"));
    fs::write(
        &record,
        format!("{}\n{}", start(1), &second[..second.len() / 2]),
    )
    .expect("write the records");

    let pids: Vec<i32> = harness.invocations().iter().map(|i| i.pid).collect();
    assert_eq!(pids, [1], "only the finished record");

    fs::write(&record, format!("{}\n{second}\n", start(1))).expect("finish the record");
    let pids: Vec<i32> = harness.invocations().iter().map(|i| i.pid).collect();
    assert_eq!(pids, [1, 2], "the record once its line ends");
}
