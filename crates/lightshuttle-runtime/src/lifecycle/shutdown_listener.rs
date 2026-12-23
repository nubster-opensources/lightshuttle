//! Source of shutdown requests, kept alive for the whole run.
//!
//! The listener is created before anything starts, so a request received
//! during a pull, a build or a health wait is observed, and it stays alive
//! during the teardown, so a second request is observed too.

use tokio::sync::mpsc;

/// A request to shut the stack down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownSignal {
    /// Ctrl-C on every platform, `SIGINT` on Unix.
    Interrupt,
    /// `SIGTERM`, Unix only.
    Terminate,
    /// A client of the control plane.
    Requested,
}

/// Source of shutdown requests, kept alive for the whole run so that a second
/// request is observed during teardown.
#[derive(Debug)]
pub struct ShutdownListener {
    sender: mpsc::Sender<ShutdownSignal>,
    receiver: mpsc::Receiver<ShutdownSignal>,
    forwarder: Option<tokio::task::JoinHandle<()>>,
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
        let mut source = SignalSource::register()?;
        let (sender, mut listener) = Self::channel_with_capacity();
        listener.forwarder = Some(tokio::spawn(async move {
            loop {
                let signal = source.next().await;
                if sender.send(signal).await.is_err() {
                    break;
                }
            }
        }));
        Ok(listener)
    }

    /// A listener fed by hand, for tests and embedders.
    #[must_use]
    pub fn channel() -> (mpsc::Sender<ShutdownSignal>, Self) {
        Self::channel_with_capacity()
    }

    fn channel_with_capacity() -> (mpsc::Sender<ShutdownSignal>, Self) {
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        (
            sender.clone(),
            Self {
                sender,
                receiver,
                forwarder: None,
            },
        )
    }

    /// A way to send requests to this listener next to its own source.
    #[must_use]
    pub fn requester(&self) -> mpsc::Sender<ShutdownSignal> {
        self.sender.clone()
    }

    /// Resolves with the next request. Pends forever once the source is closed.
    pub async fn next(&mut self) -> ShutdownSignal {
        match self.receiver.recv().await {
            Some(signal) => signal,
            None => std::future::pending().await,
        }
    }
}

impl Drop for ShutdownListener {
    fn drop(&mut self) {
        if let Some(forwarder) = self.forwarder.take() {
            forwarder.abort();
        }
    }
}

/// Number of requests buffered between the operating system and the consumer.
const CHANNEL_CAPACITY: usize = 8;

/// Operating system handlers, registered when the value is built.
#[cfg(unix)]
struct SignalSource {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl SignalSource {
    fn register() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) -> ShutdownSignal {
        tokio::select! {
            Some(()) = self.interrupt.recv() => ShutdownSignal::Interrupt,
            Some(()) = self.terminate.recv() => ShutdownSignal::Terminate,
            else => std::future::pending().await,
        }
    }
}

/// Operating system handlers, registered when the value is built.
///
/// The Windows constructors register the handler immediately, unlike
/// `tokio::signal::ctrl_c`, which registers on its first poll.
#[cfg(windows)]
struct SignalSource {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
}

#[cfg(windows)]
impl SignalSource {
    fn register() -> std::io::Result<Self> {
        Ok(Self {
            ctrl_c: tokio::signal::windows::ctrl_c()?,
            ctrl_break: tokio::signal::windows::ctrl_break()?,
        })
    }

    async fn next(&mut self) -> ShutdownSignal {
        tokio::select! {
            Some(()) = self.ctrl_c.recv() => ShutdownSignal::Interrupt,
            Some(()) = self.ctrl_break.recv() => ShutdownSignal::Interrupt,
            else => std::future::pending().await,
        }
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
    async fn a_requester_reaches_the_listener_of_the_system_signals() {
        let mut listener = ShutdownListener::install().expect("handlers are registered");

        listener
            .requester()
            .send(ShutdownSignal::Requested)
            .await
            .expect("send");

        let request = tokio::time::timeout(Duration::from_millis(200), listener.next()).await;
        assert_eq!(request.ok(), Some(ShutdownSignal::Requested));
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
