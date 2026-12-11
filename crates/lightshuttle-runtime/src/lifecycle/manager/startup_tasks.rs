//! The tasks that start the resources of a stack, and their cancellation.

use tokio::task::JoinSet;

use crate::lifecycle::error::LifecycleError;

/// The set of tasks starting the resources of one stack, one per resource.
pub(super) type StartupTasks = JoinSet<Result<(), LifecycleError>>;

/// Aborts every task of `tasks` and waits until each one has actually ended.
///
/// A task that is in the middle of a poll on another thread finishes that
/// poll before it is cancelled, so what it registers (a container id, a
/// supervised process) is registered when this returns. Waiting is bounded
/// by the longest synchronous stretch of a start, never by a grace period.
#[expect(dead_code, reason = "skeleton, wired in by the green phase of #476")]
#[allow(
    clippy::unused_async,
    reason = "skeleton, the body will await the tasks"
)]
pub(super) async fn cancel_and_join(tasks: &mut StartupTasks) {
    let _ = tasks;
}
