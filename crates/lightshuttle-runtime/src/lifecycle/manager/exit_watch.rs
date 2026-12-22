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

use crate::lifecycle::manager::{LifecycleManager, NodeHandle};
use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
use crate::runtime::{ResourceId, ResourceRuntime};
use crate::sync::lock_ignoring_poison;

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
///
/// `on_end` is given for a resource of a fork that holds host ports: when its
/// run ends on its own, the ports its dependants hold are free, so the
/// dependants are stopped and failed. `None` for every other resource.
pub(super) fn watch_exit<R: ResourceRuntime + 'static>(
    runtime: Arc<R>,
    handle: &NodeHandle,
    event_tx: broadcast::Sender<LifecycleEvent>,
    name: String,
    start_mode: StartMode,
    id: ResourceId,
    on_end: Option<LifecycleManager<R>>,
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
                let ended = node
                    .holds_run(&id)
                    .then(|| settle_after_exit(&node, &event_tx, &name, start_mode, exit_code));
                if ended.is_some() && on_end.is_some() {
                    // Settled under the lock, so no restart can read the
                    // ports of the run that ended before they are let go.
                    node.release_held_ports();
                    // The pass below must run to its end: a restart of this
                    // resource aborts the watcher it finds, and would leave
                    // the dependants not reached yet wired to the old port.
                    node.forget_exit_watcher(tokio::task::id());
                }
                drop(guard);
                // The lock of this resource is released first: failing its
                // dependants waits for theirs, and no lock is held while
                // waiting for another.
                if let (Some(reason), Some(owner)) = (ended, on_end) {
                    owner.fail_running_dependants(&name, &reason, &[]).await;
                }
                return;
            }
            tokio::time::sleep(LOCK_RETRY_INTERVAL).await;
        }
    });

    let previous = lock_ignoring_poison(&handle.exit_watcher).replace(task.abort_handle());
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
///
/// Returns how the run ended, worded for the status of a dependant that was
/// reading it.
pub(super) fn settle_after_exit(
    handle: &NodeHandle,
    event_tx: &broadcast::Sender<LifecycleEvent>,
    name: &str,
    start_mode: StartMode,
    exit_code: Option<i32>,
) -> String {
    handle.withdraw_published();
    *lock_ignoring_poison(&handle.exit_code) = exit_code;

    if start_mode == StartMode::Manual && exit_code == Some(0) {
        let _ = handle.status_tx.send(NodeStatus::Stopped);
        let _ = event_tx.send(LifecycleEvent::ResourceStopped {
            name: name.to_owned(),
        });
        return "exited with status 0".to_owned();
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
        error: reason.clone(),
    });
    reason
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lightshuttle_manifest::Manifest;

    use crate::lifecycle::manager::LifecycleManager;
    use crate::lifecycle::operation::{Operation, StartScope};
    use crate::lifecycle::plan::LifecyclePlan;
    use crate::lifecycle::status::NodeStatus;
    use crate::runtime::ResourceId;
    use crate::testkit::MockRuntime;

    const SINGLE_MANUAL_RESOURCE: &str = r"
project:
  name: app
resources:
  job:
    container:
      image: alpine
      start: manual
";

    #[tokio::test]
    async fn end_of_an_earlier_run_does_not_settle_a_node_holding_a_newer_run() {
        let manifest = Manifest::parse(SINGLE_MANUAL_RESOURCE).expect("manifest parses");
        let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (manager, _events) = LifecycleManager::new(plan, runtime);
        let permit = manager
            .try_begin("job", Operation::Start(StartScope::ResourceOnly))
            .expect("the start is admitted");
        manager.run_locked(&permit).await.expect("the job starts");
        drop(permit);
        let handle = manager.nodes.get("job").expect("node exists").clone();
        assert_eq!(handle.status_rx.borrow().clone(), NodeStatus::Healthy);

        // The node now holds a newer run, while the watcher started for the
        // earlier one is still waiting on it.
        *handle
            .container_id
            .lock()
            .expect("container_id mutex poisoned") = Some(ResourceId::new("newer-run"));

        observer.exit_with("app_job", Some(0));
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(
            handle.status_rx.borrow().clone(),
            NodeStatus::Healthy,
            "the end of an earlier run must leave the newer run alone"
        );
    }
}
