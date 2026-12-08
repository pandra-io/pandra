//! Lock files: exclusion between open files of one process, the configuration lock's key, and waits
//! that leave the executor thread free.

use std::cell::{Cell, RefCell};
use std::fs;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use pandra_fs::{LockDir, try_lock_file};
use pandra_test_support::TempDir;

/// How long a test waits for work on another thread before it fails instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Polls `future` once: its output when it completed at once, `None` when it is waiting.
///
/// A lock future dropped while it waits leaves its wait thread to take the lock and drop it.
fn poll_once<F: Future>(future: F) -> Option<F::Output> {
    let mut context = Context::from_waker(Waker::noop());
    match pin!(future).poll(&mut context) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    }
}

/// Wakes the thread that polls the future.
struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls `future` on this thread until it is ready, parking the thread while it waits, as the
/// CLI's single-threaded executor does.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        thread::park();
    }
}

/// Polls both futures from one task until both are ready.
async fn join<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut a_output, mut b_output) = (None, None);
    poll_fn(|context| {
        if a_output.is_none()
            && let Poll::Ready(output) = a.as_mut().poll(context)
        {
            a_output = Some(output);
        }
        if b_output.is_none()
            && let Poll::Ready(output) = b.as_mut().poll(context)
        {
            b_output = Some(output);
        }
        match (a_output.take(), b_output.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            (a, b) => {
                (a_output, b_output) = (a, b);
                Poll::Pending
            }
        }
    })
    .await
}

/// Runs `work` on its own thread and returns its result, failing the test if it does not finish,
/// so that a wait that never ends fails instead of hanging.
fn on_another_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(work()));
    receiver
        .recv_timeout(TIMEOUT)
        .expect("the work finishes without waiting forever")
}

/// A flag that one future sets and another awaits.
#[derive(Default)]
struct Signal {
    set: Cell<bool>,
    waker: Cell<Option<Waker>>,
}

impl Signal {
    fn set(&self) {
        self.set.set(true);
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    async fn wait(&self) {
        poll_fn(|context| {
            if self.set.get() {
                Poll::Ready(())
            } else {
                self.waker.set(Some(context.waker().clone()));
                Poll::Pending
            }
        })
        .await;
    }
}

#[test]
fn waiting_never_blocks_the_executor() {
    let dir = TempDir::new();
    let path = dir.path().to_owned();
    let events = on_another_thread(move || {
        let holder_locks = LockDir::open(&path).expect("open the lock directory");
        let waiter_locks = LockDir::open(&path).expect("open the lock directory");
        let other_locks = LockDir::open(&path).expect("open the lock directory");
        let events = RefCell::new(Vec::new());
        let released = Signal::default();
        let holder = async {
            let lock = holder_locks
                .store(|| panic!("the lock is free"))
                .await
                .expect("take the lock");
            events.borrow_mut().push("held");
            released.wait().await;
            drop(lock);
            events.borrow_mut().push("released");
        };
        // The waiter's `on_wait` signals the holder, which only a free executor thread can poll.
        let waiter = async {
            let lock = waiter_locks
                .store(|| {
                    events.borrow_mut().push("waiting");
                    released.set();
                })
                .await
                .expect("take the lock");
            events.borrow_mut().push("taken");
            // The lock handed back is held: another open file cannot take it while it lives.
            assert!(
                poll_once(other_locks.store(|| {})).is_none(),
                "the waited-for lock is held"
            );
            drop(lock);
        };
        block_on(join(holder, waiter));
        // Dropping it releases it. The try above, dropped while it waited, may take the lock for a
        // moment first, so this waits instead of trying once.
        block_on(other_locks.store(|| {}))
            .map(drop)
            .expect("take the lock after the release");
        events.into_inner()
    });
    assert_eq!(events, ["held", "waiting", "released", "taken"]);
}

#[test]
fn store_lock_excludes_another_open_file_description() {
    let dir = TempDir::new();
    let first = LockDir::open(dir.path()).expect("open the lock directory");
    let second = LockDir::open(dir.path()).expect("open the lock directory");
    let held = poll_once(first.store(|| panic!("the lock is free")))
        .expect("taken at once")
        .expect("take the lock");

    let waited = Cell::new(false);
    let waiting = poll_once(second.store(|| waited.set(true)));
    assert!(
        waiting.is_none(),
        "the second waits while the first holds the lock"
    );
    assert!(waited.get(), "on_wait runs before the wait");

    // The waiter above was dropped while it waited: it must not keep the lock once it gets it.
    drop(held);
    on_another_thread(move || block_on(second.store(|| {})).map(drop))
        .expect("the lock is taken after the release");
}

#[test]
fn configuration_lock_is_per_path() {
    let dir = TempDir::new();
    let locks = dir.path().join("locks");
    let mut first = LockDir::open(&locks).expect("open the lock directory");
    let mut second = LockDir::open(&locks).expect("open the lock directory");

    let held_a = poll_once(first.configuration(&dir.path().join("a/config.toml"), || {}))
        .expect("taken at once")
        .expect("take the lock");
    let other = poll_once(second.configuration(&dir.path().join("b/config.toml"), || {}));
    assert!(
        matches!(other, Some(Ok(_))),
        "another file's lock is free: {other:?}"
    );

    // On macOS the temporary directory is reached through a symbolic link, so this also checks
    // that the existing part of the path is canonicalized.
    let canonical = fs::canonicalize(dir.path())
        .expect("canonicalize")
        .join("config.toml");
    let held = poll_once(first.configuration(&canonical, || {}))
        .expect("taken at once")
        .expect("take the lock");
    let waited = Cell::new(false);
    let spelled = poll_once(
        second.configuration(&dir.path().join("./x/../config.toml"), || waited.set(true)),
    );
    assert!(
        spelled.is_none() && waited.get(),
        "another spelling of the same file shares its lock"
    );
    drop((held_a, held));
}

#[test]
fn configuration_lock_works_in_a_fresh_home() {
    let home = TempDir::new();
    let config = home.path().join(".config/pandra/config.toml");
    let locks = home.path().join(".local/share/pandra/locks");
    let mut first = LockDir::open(&locks).expect("open the lock directory");
    let held = poll_once(first.configuration(&config, || {}))
        .expect("taken at once")
        .expect("a missing configuration directory still has a lock");

    let still_shared = |created: &str| {
        let mut second = LockDir::open(&locks).expect("open the lock directory");
        let waited = Cell::new(false);
        let again = poll_once(second.configuration(&config, || waited.set(true)));
        assert!(
            again.is_none() && waited.get(),
            "creating {created} keeps the key"
        );
    };
    fs::create_dir_all(home.path().join(".config/pandra")).expect("create the directory");
    still_shared("the directory");
    fs::write(&config, "").expect("create the file");
    still_shared("the file");
    drop(held);
}

#[test]
fn named_locks_exclude_by_name() {
    let dir = TempDir::new();
    let mut first = LockDir::open(dir.path()).expect("open the lock directory");
    let mut second = LockDir::open(dir.path()).expect("open the lock directory");
    let held = poll_once(first.named("a", || panic!("the lock is free")))
        .expect("taken at once")
        .expect("take the lock");

    let other = poll_once(second.named("b", || panic!("another name is free")));
    assert!(
        matches!(other, Some(Ok(_))),
        "another name's lock: {other:?}"
    );

    let waits = Cell::new(0);
    let waiting = poll_once(second.named("a", || waits.set(waits.get() + 1)));
    assert!(waiting.is_none(), "the same name waits while it is held");
    assert_eq!(waits.get(), 1, "on_wait runs once before the wait");

    drop(held);
    on_another_thread(move || block_on(second.named("a", || {})).map(drop))
        .expect("the lock is taken after the release");
}

#[test]
fn try_lock_file_reports_a_held_lock() {
    let dir = TempDir::new();
    let path = dir.path().join("run.lock");
    let held = try_lock_file(&path)
        .expect("try the lock")
        .expect("the lock is free");
    assert!(
        try_lock_file(&path).expect("try the lock").is_none(),
        "the lock is held while it is kept"
    );
    drop(held);
    assert!(
        try_lock_file(&path).expect("try the lock").is_some(),
        "dropping the lock releases it"
    );
}
