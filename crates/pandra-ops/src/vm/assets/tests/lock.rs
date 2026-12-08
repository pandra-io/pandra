//! What a fetch finds once it holds the lock another process held: a part broken while it waited
//! refuses a run's fetch, and a sync reports it and prepares the rest.

use super::*;

#[tokio::test]
async fn a_part_broken_while_waiting_for_the_lock_refuses() {
    let fixture = Fixture::new();
    let (cx, _) = filled(&fixture).await;
    fs::remove_dir_all(data(&cx).join("vm/kernel")).expect("a kernel to fetch");
    let (record, _) = store(&cx)
        .references()
        .expect("records")
        .pop()
        .expect("a record");
    // Another process holds the lock, as one that downloads the same parts would.
    let mut locks = pandra_fs::LockDir::open(&data(&cx).join("locks")).expect("the lock directory");
    let held = locks.named(VM_ASSETS_LOCK, || {}).await.expect("the lock");
    let events = std::sync::Arc::new(Recorder::default());
    let waiting = cx
        .clone()
        .with_events(std::sync::Arc::<Recorder>::clone(&events));
    let (want, pins) = (fixture.want(), fixture.pins());
    let before = fixture.marks();
    let waits = || {
        events.0.lock().expect("not poisoned").iter().any(|event| {
            matches!(
                event,
                Event::LockWait {
                    lock: LockKind::VmAssets
                }
            )
        })
    };
    let release = async {
        for _ in 0..1000 {
            if waits() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(waits(), "the start waits for the lock");
        fs::write(&record, "not JSON").expect("break the record while it waits");
        drop(held);
    };
    let (ensured, ()) = tokio::join!(ensure_with(&waiting, &want, &pins), release);

    let error = ensured.expect_err("refused");
    let codes: Vec<IssueCode> = error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::RecordInvalid]);
    assert_eq!(
        fixture.requests_since(before),
        Vec::<String>::new(),
        "no download"
    );
    assert_eq!(
        store(&cx)
            .kernel("6.18.60", &fixture.kernel)
            .expect("lookup"),
        None
    );
}

/// A sync that waits for another's downloads reports a part broken meanwhile, beside the part
/// that blocked it from the start, and still fetches the part nothing blocks.
#[tokio::test]
async fn a_sync_reports_a_part_broken_while_it_waits() {
    let fixture = Fixture::new();
    let (cx, _) = filled(&fixture).await;
    fs::remove_dir_all(data(&cx).join("vm/kernel")).expect("a kernel to fetch");
    let (record, _) = store(&cx)
        .references()
        .expect("records")
        .pop()
        .expect("a record");
    let mut locks = pandra_fs::LockDir::open(&data(&cx).join("locks")).expect("the lock directory");
    let held = locks.named(VM_ASSETS_LOCK, || {}).await.expect("the lock");
    let events = std::sync::Arc::new(Recorder::default());
    let waiting = cx
        .clone()
        .with_events(std::sync::Arc::<Recorder>::clone(&events));
    // A guest this build does not pin blocks the sync from the start.
    let (want, pins) = (fixture.want(), fixture.without_guest());
    let waits = || {
        events.0.lock().expect("not poisoned").iter().any(|event| {
            matches!(
                event,
                Event::LockWait {
                    lock: LockKind::VmAssets
                }
            )
        })
    };
    let release = async {
        for _ in 0..1000 {
            if waits() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(waits(), "the sync waits for the lock");
        fs::write(&record, "not JSON").expect("break the record while it waits");
        drop(held);
    };
    let (prepared, ()) = tokio::join!(prepare_with(&waiting, &want, &pins), release);

    let (ready, blocking) = prepared.expect("prepared what it could");
    let found: Vec<(IssueCode, String)> = blocking
        .iter()
        .map(|(issue, _)| {
            let part = issue_part(issue).map_or("none", Part::as_str);
            (issue.code, part.to_owned())
        })
        .collect();
    assert_eq!(
        (ready, found),
        (
            false,
            vec![
                (IssueCode::VmAssetMissing, "guest".to_owned()),
                (IssueCode::RecordInvalid, "image".to_owned())
            ]
        )
    );
    assert!(
        store(&cx)
            .kernel("6.18.60", &fixture.kernel)
            .expect("lookup")
            .is_some(),
        "the kernel is fetched"
    );
}
