//! Cooperative cancellation.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use thiserror::Error;
use tokio::sync::Notify;

/// The operation was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("cancelled")]
pub struct Cancelled;

/// A flag that one party sets and many observe, with children that follow it.
///
/// Clones share one flag. Cancelling a token cancels its children and their children, never its
/// parent. A child holds its parent, so the parent keeps no list of children to prune.
///
/// Work that a cancel must not cut once it has begun, such as a save's writes, starts with
/// [`start_writes`](Self::start_writes), and whoever cancels can wait for it with
/// [`writing`](Self::writing).
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<Inner>);

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
    parent: Option<CancelToken>,
    /// How many [`Writes`] of this token and its children are held. Locked while the flag is set,
    /// so a cancel and a start of writes never interleave.
    writes: Mutex<usize>,
}

impl Inner {
    fn writes(&self) -> MutexGuard<'_, usize> {
        // A count is a plain number, valid whatever a panicking holder left undone.
        self.writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Writes that started under a token and its ancestors, which a cancel no longer stops; dropped
/// when they end.
#[derive(Debug)]
#[must_use = "the writes end when this is dropped"]
pub struct Writes {
    /// The token and each of its ancestors, each counting these writes.
    chain: Vec<CancelToken>,
}

impl Drop for Writes {
    fn drop(&mut self) {
        for token in &self.chain {
            let mut writes = token.0.writes();
            *writes = writes.saturating_sub(1);
        }
    }
}

impl Inner {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.parent.as_ref().is_some_and(CancelToken::is_cancelled)
    }

    /// Boxed because a child waits on its parent's wait.
    fn wait(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            loop {
                // Created before the check, so a cancel in between still wakes it.
                let notified = self.notify.notified();
                if self.cancelled.load(Ordering::SeqCst) {
                    return;
                }
                match &self.parent {
                    Some(parent) => tokio::select! {
                        () = notified => {}
                        () = parent.0.wait() => return,
                    },
                    None => notified.await,
                }
            }
        })
    }
}

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels this token and every child of it. From then on no writes start under it, so
    /// [`writing`](Self::writing) only falls.
    pub fn cancel(&self) {
        {
            let _writes = self.0.writes();
            self.0.cancelled.store(true, Ordering::SeqCst);
        }
        self.0.notify.notify_waiters();
    }

    /// Fails with [`Cancelled`] once the token is cancelled; otherwise starts writes that a cancel
    /// of the token or an ancestor no longer stops, counted by each until the guard drops. The
    /// check and the start are one step, so a cancel comes either before it, and the writes never
    /// start, or after it, and `writing` counts them.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] when the token or an ancestor was cancelled.
    pub fn start_writes(&self) -> Result<Writes, Cancelled> {
        let mut chain = vec![self.clone()];
        while let Some(parent) = chain.last().and_then(|token| token.0.parent.clone()) {
            chain.push(parent);
        }
        // From the root down, the order every start takes them in; a cancel takes only its own.
        let mut held: Vec<MutexGuard<'_, usize>> =
            chain.iter().rev().map(|token| token.0.writes()).collect();
        if chain
            .iter()
            .any(|token| token.0.cancelled.load(Ordering::SeqCst))
        {
            return Err(Cancelled);
        }
        for writes in &mut held {
            **writes += 1;
        }
        drop(held);
        Ok(Writes { chain })
    }

    /// Whether writes that [`start_writes`](Self::start_writes) started under this token or one
    /// of its children still run.
    pub fn writing(&self) -> bool {
        *self.0.writes() > 0
    }

    /// Whether the token or one of its ancestors was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// A token cancelled together with this one, which can also be cancelled alone.
    #[must_use = "a child that is dropped observes nothing"]
    pub fn child(&self) -> Self {
        Self(Arc::new(Inner {
            parent: Some(self.clone()),
            ..Inner::default()
        }))
    }

    /// Fails with [`Cancelled`] once the token is cancelled.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] when the token was cancelled.
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    /// Completes when the token or one of its ancestors is cancelled.
    pub fn cancelled(&self) -> impl Future<Output = ()> + Send + '_ {
        self.0.wait()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parent_cancels_its_children_and_a_child_does_not_cancel_its_parent() {
        let parent = CancelToken::new();
        let child = parent.child();
        let grandchild = child.child();
        child.cancel();
        assert!(child.is_cancelled() && grandchild.is_cancelled());
        assert!(!parent.is_cancelled(), "a child never cancels its parent");

        let sibling = parent.child();
        parent.cancel();
        assert!(sibling.is_cancelled());
        assert!(
            parent.child().is_cancelled(),
            "a child of a cancelled token starts cancelled"
        );
        assert_eq!(parent.check(), Err(Cancelled));
        assert_eq!(CancelToken::new().check(), Ok(()));
    }

    #[test]
    fn writes_start_only_before_a_cancel_and_count_until_they_end() {
        let root = CancelToken::new();
        let job = root.child().child();
        let writes = job.start_writes().expect("not cancelled");
        assert!(root.writing() && job.writing());
        root.cancel();
        assert!(root.writing(), "a cancel does not end writes that started");
        assert_eq!(
            root.child().start_writes().map(drop),
            Err(Cancelled),
            "no writes start after the cancel"
        );
        drop(writes);
        assert!(!root.writing());

        let parent = CancelToken::new();
        let child = parent.child();
        child.cancel();
        assert_eq!(child.start_writes().map(drop), Err(Cancelled));
        assert!(!parent.writing(), "a refused start counts nothing");
    }

    #[test]
    fn a_cancel_sees_every_start_of_writes_it_does_not_refuse() {
        use std::sync::Barrier;
        use std::thread;

        for _ in 0..2_000 {
            let root = CancelToken::new();
            let child = root.child();
            let both = Arc::new(Barrier::new(2));
            let other = Arc::clone(&both);
            let start = thread::spawn(move || {
                other.wait();
                child.start_writes()
            });
            both.wait();
            root.cancel();
            // Whoever cancelled decides here whether writes run that it must wait for.
            let seen = root.writing();
            let started = start.join().expect("the starting thread");
            assert!(
                started.is_err() || seen,
                "writes started after the cancel that did not see them"
            );
        }
    }

    #[tokio::test]
    async fn cancelled_completes_after_cancel_of_the_token_or_an_ancestor() {
        let parent = CancelToken::new();
        let child = parent.child();
        let grandchild = child.child();
        let waiting = tokio::spawn({
            let grandchild = grandchild.clone();
            async move { grandchild.cancelled().await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        parent.cancel();
        waiting.await.expect("the waiter finishes");
        grandchild.cancelled().await;
    }
}
