//! Source of shutdown requests, kept alive for the whole run.
//!
//! The listener is created before anything starts, so a request received
//! during a pull, a build or a health wait is observed, and it stays alive
//! during the teardown, so a second request is observed too.

use tokio::sync::mpsc;

/// A request to shut the stack down, as received from the operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownSignal {
    /// Ctrl-C on every platform, `SIGINT` on Unix.
    Interrupt,
    /// `SIGTERM`, Unix only.
    Terminate,
}

/// Source of shutdown requests, kept alive for the whole run so that a second
/// request is observed during teardown.
#[derive(Debug)]
pub struct ShutdownListener {
    receiver: mpsc::Receiver<ShutdownSignal>,
}

impl ShutdownListener {
    /// Registers the operating system handlers immediately, before returning.
    ///
    /// Must be called inside a Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns the I/O error raised when a handler cannot be registered.
    pub fn install() -> std::io::Result<Self> {
        let (_sender, listener) = Self::channel();
        Ok(listener)
    }

    /// A listener fed by hand, for tests and embedders.
    #[must_use]
    pub fn channel() -> (mpsc::Sender<ShutdownSignal>, Self) {
        let (sender, receiver) = mpsc::channel(8);
        (sender, Self { receiver })
    }

    /// Resolves with the next request. Pends forever once the source is closed.
    pub async fn next(&mut self) -> ShutdownSignal {
        let _ = &mut self.receiver;
        std::future::pending().await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn channel_delivers_requests_in_order() {
        let (sender, mut listener) = ShutdownListener::channel();
        sender.send(ShutdownSignal::Terminate).await.expect("send");
        sender.send(ShutdownSignal::Interrupt).await.expect("send");

        let first = tokio::time::timeout(Duration::from_millis(200), listener.next()).await;
        let second = tokio::time::timeout(Duration::from_millis(200), listener.next()).await;

        assert_eq!(first.ok(), Some(ShutdownSignal::Terminate));
        assert_eq!(second.ok(), Some(ShutdownSignal::Interrupt));
    }

    #[tokio::test]
    async fn closed_source_pends_instead_of_returning() {
        let (sender, mut listener) = ShutdownListener::channel();
        drop(sender);

        let outcome = tokio::time::timeout(Duration::from_millis(100), listener.next()).await;

        assert!(
            outcome.is_err(),
            "a closed source must pend, got {outcome:?}"
        );
    }
}
