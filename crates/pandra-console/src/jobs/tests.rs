use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pandra_ops::{
    ApplyMode, ApplyRequest, ConfigChange, Replace, SecretInput, SecretSetRequest, StoreChoice,
    config_apply, config_secret_check,
};
use pandra_protocol::SecretName;
use pandra_secrets::SecretValue;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::ANOTHER_CHANGE;
use crate::jobs::{Job, MAX_LOADS};
use crate::style::Coloring;
use crate::testing::{
    PATIENCE, Probe, ProbeLog, Sandbox, drawn, held, idle, key, ready, settle, text,
};

/// The key a probe runs its change with.
fn save() -> KeyEvent {
    KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)
}

#[test]
fn a_result_for_a_screen_left_is_dropped() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (job, load) = held("late");
    log.queue_load(job);
    app.push(Box::new(Probe::new("probe", &log)));
    load.started.recv().expect("the load starts");
    app.key(key(KeyCode::Esc));
    load.release.send(()).expect("release the load");
    settle(&mut app);
    assert_eq!(log.seen(), Vec::<String>::new());
}

#[test]
fn an_older_generation_is_dropped_on_a_screen_that_stays() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (job, tick) = held("stale");
    log.queue_load(job);
    app.push(Box::new(Probe::new("probe", &log)));
    tick.started.recv().expect("the tick's load starts");
    log.queue_change(ready("saved"));
    log.queue_load(ready("fresh"));
    app.key(save());
    // The change, then the reload it starts, which finishes while the tick's load is held; the
    // panels' reloads after the change arrive among them.
    let deadline = Instant::now() + PATIENCE;
    while log.seen().len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", log.seen());
        app.receive(Duration::from_millis(20));
    }
    tick.release.send(()).expect("release the tick's load");
    idle(&mut app);
    assert_eq!(log.seen(), ["saved", "fresh"]);
}

#[test]
fn the_loads_never_pass_the_cap() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let mut held_loads = Vec::new();
    for _ in 0..MAX_LOADS {
        let (job, load) = held("left");
        log.queue_load(job);
        app.push(Box::new(Probe::new("probe", &log)));
        load.started.recv().expect("a load under the cap starts");
        app.key(key(KeyCode::Esc));
        held_loads.push(load);
    }
    let (job, fifth) = held("fifth");
    log.queue_load(job);
    app.push(Box::new(Probe::new("probe", &log)));
    // A load the cap stops is dropped unstarted, which closes its channel.
    assert_eq!(fifth.started.recv(), Err(mpsc::RecvError));
    let first = held_loads.remove(0);
    first.release.send(()).expect("release a load");
    settle(&mut app);
    let (job, again) = held("again");
    log.queue_load(job);
    app.tick();
    again.started.recv().expect("a load starts once one ended");
}

#[test]
fn closing_cancels_and_joins_the_jobs() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (started_tx, started) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&cancelled);
    log.queue_load(Job::new(move |cx| async move {
        let _ = started_tx.send(());
        cx.cancel().cancelled().await;
        seen.store(true, Ordering::SeqCst);
        Ok(String::new())
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    started.recv().expect("the job starts");
    app.close(PATIENCE);
    assert!(cancelled.load(Ordering::SeqCst), "the job saw the cancel");
    assert!(!app.busy(), "its thread is joined");
}

#[test]
fn closing_does_not_wait_forever() {
    use rustix::fs::{Mode, OFlags};

    let sandbox = Sandbox::new();
    let fifo = sandbox.root.path().join("value");
    let made = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo {}", fifo.display());
    sandbox.config(&format!("[secrets.tok]\nfile = \"{}\"\n", fifo.display()));
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_load(Job::new(|cx| async move {
        let name = SecretName::try_new("tok").expect("a secret name");
        config_secret_check(&cx, name).await.map(|_| String::new())
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    // A writer opens without waiting only once the check's read has the FIFO open; holding it
    // open without writing keeps that read blocked.
    let deadline = Instant::now() + PATIENCE;
    let writer = loop {
        match rustix::fs::open(&fifo, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
            Ok(writer) => break writer,
            Err(error) => {
                assert!(Instant::now() < deadline, "the read never started: {error}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    // Releases the read after a while even when closing waits for it, so that a close that never
    // returns fails the bound below instead of hanging the test.
    let (release, released) = mpsc::channel::<()>();
    let escape = std::thread::spawn(move || {
        let _ = released.recv_timeout(Duration::from_secs(5));
        drop(writer);
    });
    let closing = Instant::now();
    app.close(Duration::from_millis(200));
    let took = closing.elapsed();
    let blocked = app.busy();
    release.send(()).expect("release the read");
    escape.join().expect("the releasing thread");
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert!(blocked, "the read still blocked when closing returned");
    settle(&mut app);
    assert!(!app.busy(), "its thread is joined");
}

#[test]
fn one_mutation_at_a_time() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (job, first) = held("first");
    log.queue_change(job);
    let (job, second) = held("second");
    log.queue_change(job);
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(save());
    first.started.recv().expect("the first change starts");
    app.key(save());
    assert!(text(&drawn(&mut app, 100, 30)).contains(ANOTHER_CHANGE));
    assert_eq!(second.started.recv(), Err(mpsc::RecvError));
    first.release.send(()).expect("release the first change");
    settle(&mut app);
    assert_eq!(log.seen(), ["first"]);
}

#[test]
fn a_change_of_a_screen_left_ends_in_a_notice() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (job, change) = held("saved");
    log.queue_change(job);
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(save());
    change.started.recv().expect("the change starts");
    app.key(key(KeyCode::Esc));
    change.release.send(()).expect("release the change");
    settle(&mut app);
    assert_eq!(log.seen(), Vec::<String>::new());
    assert!(text(&drawn(&mut app, 100, 30)).contains("Done"));
}

/// `config secret set NAME --keychain` with `value` typed.
fn typed(name: &str, value: &str) -> ConfigChange {
    ConfigChange::SecretSet(SecretSetRequest {
        name: SecretName::try_new(name).expect("a secret name"),
        store: Some(StoreChoice::Keychain),
        replace: Replace::No,
        input: SecretInput::Given(SecretValue::new(value.to_owned())),
    })
}

#[test]
fn closing_waits_for_a_save_that_has_started_writing() {
    let mut sandbox = Sandbox::new();
    let keychain = sandbox.keychain();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_change(Job::new(|cx| async move {
        config_apply(
            &cx,
            ApplyRequest {
                changes: vec![typed("first", "value-1"), typed("second", "value-2")],
                mode: ApplyMode::Save,
                expected: None,
            },
        )
        .await
        .map(|_| String::new())
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    keychain.hold();
    app.key(save());
    let deadline = Instant::now() + PATIENCE;
    while !keychain.holding() {
        assert!(!app.receive(Duration::ZERO), "the change ended first");
        assert!(Instant::now() < deadline, "the first write never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Released only once closing has passed its deadline, which is at once.
    let releasing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        keychain.release();
        keychain
    });
    app.close(Duration::ZERO);
    let keychain = releasing.join().expect("the releasing thread");
    assert_eq!(keychain.writes().len(), 2, "both items are written");
    let text = std::fs::read_to_string(file).expect("read the configuration");
    assert!(
        text.contains("[secrets.first]") && text.contains("[secrets.second]"),
        "{text}"
    );
    // The save's thread ends after its writes, which is all closing waits for: its result comes
    // once the operation has returned.
    idle(&mut app);
}

#[test]
fn no_save_starts_writing_once_closing_cancelled_it() {
    let sandbox = Sandbox::new();
    let marker = sandbox.root.path().join("written");
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (started_tx, started) = mpsc::channel();
    let written = marker.clone();
    log.queue_change(Job::new(move |cx| async move {
        let _ = started_tx.send(());
        // Paused before its writes until closing has decided, as a slow save would be.
        cx.cancel().cancelled().await;
        if let Ok(_writes) = cx.cancel().start_writes() {
            std::fs::write(&written, "").expect("write the marker");
        }
        Ok(String::new())
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(save());
    started.recv().expect("the change starts");
    app.close(PATIENCE);
    assert!(!app.busy(), "its thread is joined");
    assert!(!marker.exists(), "the change wrote after the cancel");
}

#[test]
fn a_job_that_panics_ends_with_an_error() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_change(Job::new(|_cx| async move {
        assert!(std::hint::black_box(false), "a bug in the operation");
        Ok(String::new())
    }));
    log.queue_change(ready("second"));
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(save());
    idle(&mut app);
    // The change's slot is free again.
    app.key(save());
    idle(&mut app);
    assert_eq!(
        log.seen(),
        [
            "error: the operation stopped on an internal error",
            "second"
        ]
    );
}

/// A change's value that carries its operation's result.
struct Outcome(Result<(), pandra_ops::OpError>);

impl crate::jobs::Failure for Outcome {
    fn failure(&self) -> Option<&pandra_ops::OpError> {
        self.0.as_ref().err()
    }
}

#[test]
fn a_change_of_a_screen_left_that_failed_says_so() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (started_tx, started) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    log.queue_change(
        Job::new(move |_cx| async move {
            let _ = started_tx.send(());
            let _ = released.recv();
            Ok(Outcome(Err(pandra_ops::OpError::new(
                pandra_protocol::ErrorCode::Interrupted,
                "the pull was cut",
            )
            .with_remediation(pandra_ops::Remediation {
                command: pandra_protocol::CommandLine::new(["pandra", "pull", "again"]),
                needs_user: false,
                description: "Pull it again".to_owned(),
            }))))
        })
        .failing::<Outcome>(),
    );
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(save());
    started.recv().expect("the change starts");
    app.key(key(KeyCode::Esc));
    release.send(()).expect("release the change");
    settle(&mut app);
    let shown = text(&drawn(&mut app, 100, 30));
    // The error pop-up, with the steps that fix it.
    assert_eq!(
        app.stack
            .last()
            .map(|top| top.screen.title().to_string())
            .as_deref(),
        Some("Error")
    );
    assert!(shown.contains("pandra pull again"), "{shown}");
    assert!(!shown.contains("Done"), "{shown}");
}

#[test]
fn a_stream_counts_as_a_load() {
    use crate::jobs::{Jobs, MAX_LOADS, ScreenId};

    let sandbox = Sandbox::new();
    let (prompter, _prompts) = crate::prompter::ConsolePrompter::new();
    let mut jobs = Jobs::new(sandbox.context(), prompter, pandra_fs::CancelToken::new());
    let (stream, streaming) = held("stream");
    assert!(jobs.load(ScreenId::next(), stream.streaming()));
    streaming.started.recv().expect("the stream starts");
    let mut holds = Vec::new();
    for _ in 1..MAX_LOADS {
        let (load, holding) = held("load");
        assert!(jobs.load(ScreenId::next(), load));
        holding.started.recv().expect("a load starts");
        holds.push(holding);
    }
    let (fifth, _) = held("fifth");
    assert!(
        !jobs.load(ScreenId::next(), fifth),
        "the cap counts the stream"
    );
}
