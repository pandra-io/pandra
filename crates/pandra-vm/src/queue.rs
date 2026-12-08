//! The machine's private serial queue, on which every call on the machine, its devices, and its
//! configuration objects runs, as Virtualization.framework requires.

use dispatch2::{DispatchQueue, DispatchRetained};
use tokio::sync::oneshot;

/// The label of every machine's queue.
const QUEUE_LABEL: &str = "io.pandra.vm";

/// A serial dispatch queue of one machine.
#[derive(Debug, Clone)]
pub(crate) struct VmQueue(DispatchRetained<DispatchQueue>);

impl VmQueue {
    /// A new serial queue.
    pub(crate) fn new() -> Self {
        // No attribute makes a serial queue.
        Self(DispatchQueue::new(QUEUE_LABEL, None))
    }

    /// Runs `work` on the queue and gives its result. A dropped future leaves `work` to the queue,
    /// and a result that nobody takes, sent or not, is released on the queue, so objects made on
    /// the queue are released on it.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = oneshot::channel();
        let queue = self.clone();
        self.0.exec_async(move || {
            // A receiver that is gone gives the result back, and it is dropped here, on the queue.
            let _ = sender.send(Returned {
                value: Some(work()),
                queue,
            });
        });
        receiver
            .await
            .expect("the queue runs every closure it is given, and none of them panics")
            .take()
    }

    /// Posts `work` to the queue without waiting for it.
    pub(crate) fn post(&self, work: impl FnOnce() + Send + 'static) {
        self.0.exec_async(work);
    }

    /// The queue as the framework takes it.
    pub(crate) fn as_dispatch(&self) -> &DispatchQueue {
        &self.0
    }
}

/// A result of `VmQueue::run` on its way back: one that a dropped receiver releases unread is
/// released on its queue.
struct Returned<T: Send + 'static> {
    value: Option<T>,
    queue: VmQueue,
}

impl<T: Send + 'static> Returned<T> {
    fn take(mut self) -> T {
        self.value.take().expect("a result is taken once")
    }
}

impl<T: Send + 'static> Drop for Returned<T> {
    fn drop(&mut self) {
        if let Some(value) = self.value.take() {
            self.queue.post(move || drop(value));
        }
    }
}

/// Objects of the framework, which may move between threads only to be used and released on
/// their machine's queue.
#[derive(Debug)]
pub(crate) struct OnQueue<T>(T);

impl<T> OnQueue<T> {
    /// Wraps objects that were made on a machine's queue.
    pub(crate) fn new(objects: T) -> Self {
        Self(objects)
    }

    /// The objects, to be used only in a closure that runs on their machine's queue.
    pub(crate) fn get(&self) -> &T {
        &self.0
    }
}

// SAFETY: the framework's objects are reference counted with atomic retain and release, so
// moving a reference to another thread is sound; what the framework requires is that every
// message to them is sent on their machine's queue, and the crate calls `get` only in closures
// that `VmQueue::run` or `VmQueue::post` runs there, and releases the objects there too.
#[expect(
    unsafe_code,
    reason = "the framework's objects cross threads only to reach their queue"
)]
unsafe impl<T> Send for OnQueue<T> {}
// SAFETY: as for `Send`: shared references are dereferenced only on the machine's queue, which is
// serial, so no two threads use the objects at once.
#[expect(
    unsafe_code,
    reason = "the framework's objects cross threads only to reach their queue"
)]
unsafe impl<T> Sync for OnQueue<T> {}

#[cfg(test)]
mod tests {
    use std::future::Future as _;
    use std::sync::{Arc, Mutex, mpsc};
    use std::task::{Context, Waker};
    use std::thread::{self, ThreadId};

    use super::*;

    /// Records the thread it is dropped on.
    struct Witness(Arc<Mutex<Option<ThreadId>>>);

    impl Drop for Witness {
        fn drop(&mut self) {
            *self.0.lock().expect("not poisoned") = Some(thread::current().id());
        }
    }

    #[test]
    fn an_unread_result_is_released_on_the_queue() {
        let queue = VmQueue::new();
        let dropped = Arc::new(Mutex::new(None));
        let witness = Witness(Arc::clone(&dropped));
        // The work waits until the first poll has returned, so the queue cannot answer inside it.
        let (open, gate) = mpsc::channel::<()>();
        let mut running = Box::pin(queue.run(move || {
            gate.recv().expect("the gate opens");
            witness
        }));
        // The first poll posts the work; the queue then runs it and sends its result.
        assert!(
            running
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending(),
            "the queue has not answered yet"
        );
        open.send(()).expect("the work waits on the gate");
        // A serial queue runs this after the work, its send included.
        queue.0.exec_sync(|| {});
        drop(running);
        // Once the queue ran what it was given, every release it took is done.
        queue.0.exec_sync(|| {});
        let on = dropped.lock().expect("not poisoned").expect("dropped");
        assert_ne!(
            on,
            thread::current().id(),
            "released off the caller's thread"
        );
    }
}
