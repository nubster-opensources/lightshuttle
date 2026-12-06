//! Shared helpers for the integration tests of this crate.

#![allow(dead_code)]

use std::time::Duration;

/// Polls `condition` every `interval` until it holds or `deadline` elapses,
/// and returns whether it held.
///
/// A deadline replaces a fixed sleep: a passing run returns as soon as the
/// condition is true, and a loaded runner gets the whole budget before the
/// test concludes it never held. The condition is evaluated one last time at
/// the deadline, so a condition that became true during the final sleep is
/// not missed.
pub(crate) async fn poll_until<F, Fut>(
    deadline: Duration,
    interval: Duration,
    mut condition: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let give_up_at = tokio::time::Instant::now() + deadline;
    loop {
        if condition().await {
            return true;
        }
        if tokio::time::Instant::now() >= give_up_at {
            return false;
        }
        tokio::time::sleep(interval).await;
    }
}
