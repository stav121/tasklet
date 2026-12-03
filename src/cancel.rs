//! A one-way cooperative cancellation flag shared between the scheduler and a task.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
}

/// A cheaply-clonable cancellation flag. Once cancelled it stays cancelled.
///
/// A token made with [`child`](Self::child) is also cancelled when its parent is: a run's
/// token is a child of its task's token, so stopping the task stops the run, while
/// cancelling the run leaves the task alone.
#[derive(Clone, Debug, Default)]
pub(crate) struct CancelToken {
    inner: Arc<Inner>,
    parent: Option<Arc<Inner>>,
}

impl CancelToken {
    /// Create a token that is not cancelled.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A new token that is cancelled when this one is, and can also be cancelled on
    /// its own without affecting this one. Only one level is kept: the child of a child
    /// follows the immediate parent's own flag, which is all the scheduler needs.
    pub(crate) fn child(&self) -> Self {
        CancelToken {
            inner: Arc::new(Inner::default()),
            parent: Some(self.inner.clone()),
        }
    }

    /// Cancel the token and wake every task waiting in [`cancelled`](Self::cancelled).
    pub(crate) fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    /// Whether the token, or its parent, has been cancelled.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
            || self
                .parent
                .as_ref()
                .is_some_and(|parent| parent.cancelled.load(Ordering::SeqCst))
    }

    /// Resolve once the token or its parent is cancelled (immediately if it already is).
    pub(crate) async fn cancelled(&self) {
        loop {
            let own = self.inner.notify.notified();
            tokio::pin!(own);
            // Register as a waiter before re-checking the flag, so a `cancel` that lands
            // between the check and the await still wakes us.
            own.as_mut().enable();
            match &self.parent {
                Some(parent) => {
                    let inherited = parent.notify.notified();
                    tokio::pin!(inherited);
                    inherited.as_mut().enable();
                    if self.is_cancelled() {
                        return;
                    }
                    tokio::select! {
                        _ = own => {}
                        _ = inherited => {}
                    }
                }
                None => {
                    if self.is_cancelled() {
                        return;
                    }
                    own.await;
                }
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn test_cancelled_resolves_after_cancel() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        let waiter = {
            let token = token.clone();
            tokio::spawn(async move { token.cancelled().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("waiter was not woken")
            .unwrap();
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn test_child_follows_parent_but_not_the_reverse() {
        let parent = CancelToken::new();
        let child = parent.child();
        child.cancel();
        assert!(child.is_cancelled());
        assert!(!parent.is_cancelled());

        let parent = CancelToken::new();
        let child = parent.child();
        let waiter = {
            let child = child.clone();
            tokio::spawn(async move { child.cancelled().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        parent.cancel();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("a child must wake when its parent is cancelled")
            .unwrap();
        assert!(child.is_cancelled());
    }

    #[tokio::test]
    async fn test_child_wakes_on_its_own_cancel() {
        let parent = CancelToken::new();
        let child = parent.child();
        let waiter = {
            let child = child.clone();
            tokio::spawn(async move { child.cancelled().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        child.cancel();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("a child must wake on its own cancel")
            .unwrap();
    }

    #[tokio::test]
    async fn test_cancelled_resolves_immediately_when_already_cancelled() {
        let token = CancelToken::new();
        token.cancel();
        tokio::time::timeout(Duration::from_millis(100), token.cancelled())
            .await
            .expect("an already-cancelled token must resolve at once");
    }
}
