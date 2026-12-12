//! Cooperative cancellation primitives built on `tokio::sync::watch`.

use tokio::sync::watch;

pub const CANCELLED_ERROR: &str = "Operation cancelled.";

pub fn is_cancelled_error(error: &str) -> bool {
    error == CANCELLED_ERROR
}

#[derive(Debug)]
pub struct CancelHandle {
    tx: watch::Sender<bool>,
}

impl CancelHandle {
    pub fn cancel(&self) -> bool {
        if *self.tx.borrow() {
            return false;
        }
        let _ = self.tx.send(true);
        true
    }
}

#[derive(Debug, Clone)]
pub struct CancelToken {
    rx: watch::Receiver<bool>,
}

impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub fn check(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err(CANCELLED_ERROR.to_string())
        } else {
            Ok(())
        }
    }

    /// Resolves as soon as the token is cancelled (immediately if already cancelled).
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut rx = self.rx.clone();
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

pub fn cancel_pair() -> (CancelHandle, CancelToken) {
    let (tx, rx) = watch::channel(false);
    (CancelHandle { tx }, CancelToken { rx })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_token_notifies_waiters_and_fails_check() {
        let (handle, token) = cancel_pair();
        assert!(token.check().is_ok());

        let waiter = token.clone();
        let task = tokio::spawn(async move {
            waiter.cancelled().await;
            waiter.check()
        });

        assert!(handle.cancel());
        assert!(!handle.cancel(), "second cancel is a no-op");

        let err = task
            .await
            .expect("join")
            .expect_err("cancelled token must fail check");
        assert!(is_cancelled_error(&err));
    }
}
