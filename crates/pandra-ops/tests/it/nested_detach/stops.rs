//! How a link's end stops the harness its child's run left, and when it leaves it alone.

use super::*;

#[tokio::test]
async fn a_link_s_end_stops_the_harness_once_the_child_s_lock_is_freed() {
    let f = RunFixture::builder()
        .options(ContextOptions {
            link_lock_wait: Some(Duration::from_secs(60)),
            ..ContextOptions::default()
        })
        .build()
        .await;
    let (session, run) = finished_session(&f).await;
    let mut sleep = leave_sleep(&f, &run);
    let LockAttempt::Acquired(lock) = f.sessions().try_lock_session(&session).expect("tried")
    else {
        panic!("the session is free");
    };
    let parent = Parent::begin(&f, InteractionMode::Headless);
    let mut link = Link::reserve(parent.socket(), &parent.id(), &run).await;
    link.bind(&session).await;

    // A killed child's owner: its link ends, while its session lock is still held.
    link.writer.shutdown().await.expect("end the link");
    let early = tokio::time::timeout(Duration::from_millis(300), link.ended()).await;
    assert!(early.is_err(), "the owner waits while the lock is held");
    assert!(sleep.try_wait().expect("looked at").is_none());
    drop(lock);

    let (closed, signal) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(10), link.ended()),
        ended_by(&mut sleep, Duration::from_secs(10))
    );
    closed.expect("the owner closes the link once it stopped the harness");
    assert_eq!(signal, Some(15), "stopped by SIGTERM");
}

/// A run's record names the session a link binds as the session it is in or as one it created:
/// a resumed run created none, and a run can create a session and move on to another.
#[tokio::test]
async fn a_leftover_of_a_run_that_names_its_session_either_way_is_stopped() {
    let f = RunFixture::new().await;
    let (session, run) = finished_session(&f).await;
    let (other, _) = finished_session(&f).await;
    let rows = [
        ("a run that resumed the session", Some(session), vec![]),
        (
            "a run that created the session and moved on",
            Some(other),
            vec![session],
        ),
    ];
    for (name, active, created) in rows {
        let mut sleep = leave_sleep(&f, &run);
        let sessions = f.sessions();
        let mut record = sessions.read_run(&run).expect("readable").expect("the run");
        record.active_session = active;
        record.sessions_created = created;
        sessions.write_run(&record).expect("write the run");
        let cx = f.context(&[]);

        let (stopped, signal) = tokio::join!(
            stop_reserved_leftover(cx.dirs(), &session, &run, Duration::ZERO),
            ended_by(&mut sleep, Duration::from_secs(10))
        );

        assert_eq!(stopped, Leftover::Stopped, "{name}");
        assert_eq!(signal, Some(15), "{name}: stopped by SIGTERM");
    }
}

#[tokio::test]
async fn a_lock_still_held_when_the_wait_ends_leaves_the_leftover_alone() {
    let f = RunFixture::new().await;
    let (session, run) = finished_session(&f).await;
    let mut sleep = leave_sleep(&f, &run);
    let cx = f.context(&[]);
    let LockAttempt::Acquired(lock) = f.sessions().try_lock_session(&session).expect("tried")
    else {
        panic!("the session is free");
    };
    // Freed after the wait ended, before the next try would come.
    let freed = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(lock);
    };

    // On paused time the wait ends exactly at its deadline, which is when it began.
    tokio::time::pause();
    let (stopped, ()) = tokio::join!(
        stop_reserved_leftover(cx.dirs(), &session, &run, Duration::ZERO),
        freed
    );
    tokio::time::resume();

    assert_eq!(stopped, Leftover::Absent);
    assert!(
        sleep.try_wait().expect("looked at").is_none(),
        "a harness whose session stayed locked through the wait is left alone"
    );
}
