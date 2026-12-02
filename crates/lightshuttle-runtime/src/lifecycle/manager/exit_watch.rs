//! Following a resource that ends on its own.
//!
//! A task per started resource waits for the runtime to report the end of the
//! run, then settles the node: a manual resource that returned status zero is
//! finished, which reads as stopped, and any other end is a failure. An
//! automatic resource is a service, so for it every end is a failure, status
//! zero included.
//!
//! A watcher that cannot read the end of its run logs a warning and leaves the
//! status as it is.
//!
//! A stop requested through the manager is never read as an end. The stop
//! aborts the watcher before it touches the resource, and the watcher only
//! settles a node that still holds the run it was started for.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::StartMode;
use tokio::sync::broadcast;
use tracing::warn;

use crate::lifecycle::manager::NodeHandle;
use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
use crate::runtime::{ResourceId, ResourceRuntime};

/// How often a watcher whose resource has ended looks again for an operation
/// to release the node before settling it.
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// Start watching the run of `name` behind `id`, replacing any earlier
/// watcher of the node.
///
/// Called once the run is up. The watcher settles the node when the runtime
/// reports the end of the run, unless the node no longer holds that run by
/// then. An operation holding the node at that moment is waited for, never
/// raced: settling takes the node's lock, and a stop that got there first has
/// already cleared the run.
pub(super) fn watch_exit<R: ResourceRuntime + 'static>(
    runtime: Arc<R>,
    handle: &NodeHandle,
    event_tx: broadcast::Sender<LifecycleEvent>,
    name: String,
    start_mode: StartMode,
    id: ResourceId,
) {
    let node = handle.clone();
    let task = tokio::spawn(async move {
        let exit_code = match runtime.wait_exit(&id).await {
            Ok(exit_code) => exit_code,
            Err(error) => {
                // The status is left alone: a daemon out of reach for a
                // moment says nothing about the resource itself.
                warn!(resource = %name, %error, "could not follow the end of the resource");
                return;
            }
        };
        loop {
            if !node.holds_run(&id) {
                return;
            }
            if let Ok(guard) = Arc::clone(&node.operation_lock).try_lock_owned() {
                if node.holds_run(&id) {
                    settle_after_exit(&node, &event_tx, &name, start_mode, exit_code);
                }
                drop(guard);
                return;
            }
            tokio::time::sleep(LOCK_RETRY_INTERVAL).await;
        }
    });

    let previous = handle
        .exit_watcher
        .lock()
        .expect("exit_watcher mutex poisoned")
        .replace(task.abort_handle());
    if let Some(previous) = previous {
        previous.abort();
    }
}

/// Record that the run of `name` ended on its own with `exit_code`, `None`
/// meaning a signal ended it.
///
/// The container is kept on the node: its logs stay readable, and the next
/// start, stop or teardown removes it. What the run published (start instant,
/// addresses, outputs) is withdrawn, so a dependent started later reads fresh
/// ones.
pub(super) fn settle_after_exit(
    handle: &NodeHandle,
    event_tx: &broadcast::Sender<LifecycleEvent>,
    name: &str,
    start_mode: StartMode,
    exit_code: Option<i32>,
) {
    *handle.started_at.lock().expect("started_at mutex poisoned") = None;
    handle
        .addresses
        .lock()
        .expect("addresses mutex poisoned")
        .clear();
    let _ = handle.outputs_tx.send(None);
    *handle.exit_code.lock().expect("exit_code mutex poisoned") = exit_code;

    if start_mode == StartMode::Manual && exit_code == Some(0) {
        let _ = handle.status_tx.send(NodeStatus::Stopped);
        let _ = event_tx.send(LifecycleEvent::ResourceStopped {
            name: name.to_owned(),
        });
        return;
    }

    let reason = match (start_mode, exit_code) {
        (StartMode::Automatic, Some(code)) => {
            format!("exited with status {code} instead of staying up")
        }
        (StartMode::Automatic, None) => "was ended by a signal instead of staying up".to_owned(),
        (StartMode::Manual, Some(code)) => format!("exited with status {code}"),
        (StartMode::Manual, None) => "was ended by a signal".to_owned(),
    };
    let _ = handle.status_tx.send(NodeStatus::Failed {
        reason: reason.clone(),
    });
    let _ = event_tx.send(LifecycleEvent::ResourceFailed {
        name: name.to_owned(),
        error: reason,
    });
}
