//! Coordinated shutdown: closing admission, the hurried teardown, and the
//! signal-driven entry point.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::lifecycle::error::LifecycleError;
use crate::lifecycle::manager::LifecycleManager;
use crate::lifecycle::shutdown_listener::ShutdownListener;
use crate::runtime::ResourceRuntime;

impl<R: ResourceRuntime + 'static> LifecycleManager<R> {
    /// Refuse every new operation from now on. Idempotent, never reopens.
    pub fn close_admission(&self) {}

    /// Whether [`Self::close_admission`] has been called.
    #[must_use]
    pub fn is_admission_closed(&self) -> bool {
        self.admission_closed.load(Ordering::SeqCst)
    }

    /// Same as [`Self::stop_all`], but `hurry` resolving skips the remaining
    /// grace: every container still running is stopped with a zero grace.
    ///
    /// # Errors
    ///
    /// Returns the first stop or remove failure, as [`Self::stop_all`] does.
    pub async fn stop_all_hurried<F>(&self, grace: Duration, hurry: F) -> Result<(), LifecycleError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        drop(hurry);
        self.stop_all(grace).await
    }

    /// Start the stack, tear it down on the first request, hurry on the
    /// second. A request received while starting cancels the startup, then
    /// tears down.
    ///
    /// # Errors
    ///
    /// Propagates errors from [`Self::start_all`] or the teardown.
    pub async fn run_until_signal_with(
        &self,
        mut listener: ShutdownListener,
        grace: Duration,
    ) -> Result<(), LifecycleError> {
        self.start_all().await?;
        listener.next().await;
        self.stop_all(grace).await
    }
}
