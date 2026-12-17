//! Coordinated shutdown: closing admission, the hurried teardown, and the
//! signal-driven entry point.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::OwnedMutexGuard;
use tokio::time::Instant;
use tracing::{Instrument, info, info_span, warn};

use crate::error::RuntimeError;
use crate::lifecycle::error::LifecycleError;
use crate::lifecycle::manager::startup_tasks::{StartupTasks, cancel_and_join};
use crate::lifecycle::manager::{LifecycleManager, NodeHandle};
use crate::lifecycle::plan::PlanNode;
use crate::lifecycle::shutdown_listener::ShutdownListener;
use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
use crate::runtime::{ResourceId, ResourceRuntime};
use crate::sync::lock_ignoring_poison;

/// The request to skip the remaining grace, observed at most once.
struct Hurry<'a, F> {
    signal: Pin<&'a mut F>,
    is_hurried: bool,
}

impl<F: Future<Output = ()>> Hurry<'_, F> {
    /// Resolves once the request has arrived, immediately if it already has.
    /// Safe to drop and call again.
    async fn requested(&mut self) {
        if !self.is_hurried {
            self.signal.as_mut().await;
            self.is_hurried = true;
        }
    }
}

/// Whether a status is one a resource may rest in once the stack is down.
fn is_terminal(status: &NodeStatus) -> bool {
    matches!(status, NodeStatus::Stopped | NodeStatus::Failed { .. })
}

impl<R: ResourceRuntime + 'static> LifecycleManager<R> {
    /// Refuse every new operation from now on. Idempotent, never reopens.
    pub fn close_admission(&self) {
        self.admission_closed.store(true, Ordering::SeqCst);
    }

    /// Whether [`Self::close_admission`] has been called.
    #[must_use]
    pub fn is_admission_closed(&self) -> bool {
        self.admission_closed.load(Ordering::SeqCst)
    }

    /// Same as [`Self::stop_all`], but `hurry` resolving skips the remaining
    /// grace: every container still running is stopped with a zero grace, and
    /// a stop already in progress is relaunched with a zero grace.
    ///
    /// # Errors
    ///
    /// Returns the first stop or remove failure, as [`Self::stop_all`] does.
    pub async fn stop_all_hurried<F>(&self, grace: Duration, hurry: F) -> Result<(), LifecycleError>
    where
        F: Future<Output = ()> + Send,
    {
        self.close_admission();
        let _ = self.event_tx.send(LifecycleEvent::StackStopping);
        for handle in self.nodes.values() {
            handle.abort_exit_watcher();
        }

        let mut hurry = std::pin::pin!(hurry);
        let mut hurry = Hurry {
            signal: hurry.as_mut(),
            is_hurried: false,
        };

        let (_held_locks, unlocked) = self.await_operations_in_flight(grace, &mut hurry).await;

        let mut errors: Vec<(String, RuntimeError)> = Vec::new();
        for node in self.plan.nodes().iter().rev() {
            if let Err(source) = self.take_down(node, grace, &mut hurry).await {
                errors.push((node.name.clone(), source));
            }
        }
        for name in &unlocked {
            self.sweep_late_operation(name).await;
        }

        let _ = self.event_tx.send(LifecycleEvent::StackStopped);

        // Containers that failed to stop may still hold endpoints, causing the
        // daemon to reject the request: log the failure and continue so callers
        // always see the primary stop errors, not a secondary network error.
        if let Some(scope) = self.plan.nodes().first().map(|node| &node.scope)
            && let Err(e) = self.runtime.teardown_instance_network(scope).await
        {
            warn!(error = %e, "could not remove project network");
        }

        if let Some((resource, source)) = errors.into_iter().next() {
            return Err(LifecycleError::Stop { resource, source });
        }
        Ok(())
    }

    /// Start the stack, tear it down on the first request, hurry on the
    /// second. A request received while starting cancels the startup, then
    /// tears down.
    ///
    /// # Errors
    ///
    /// Propagates errors from [`Self::start_all`] or the teardown. A request
    /// received during the startup is not an error.
    pub async fn run_until_signal_with(
        &self,
        mut listener: ShutdownListener,
        grace: Duration,
    ) -> Result<(), LifecycleError> {
        self.run_until_signal_borrowing(&mut listener, grace)
            .await
            .0
    }

    /// Same as [`Self::run_until_signal_with`], over a listener the caller
    /// keeps, so that it can go on watching for requests once the stack is
    /// down. Returns the outcome with whether the teardown was hurried, that
    /// is whether a second request was received and consumed by it.
    pub async fn run_until_signal_borrowing(
        &self,
        listener: &mut ShutdownListener,
        grace: Duration,
    ) -> (Result<(), LifecycleError>, bool) {
        let mut tasks = StartupTasks::new();
        let started = {
            let start = self.start_all_into(&mut tasks);
            tokio::pin!(start);
            tokio::select! {
                result = &mut start => Some(result),
                signal = listener.next() => {
                    info!(?signal, "shutdown requested during startup");
                    None
                }
            }
        };
        if started.is_none() {
            cancel_and_join(&mut tasks).await;
        }
        match started {
            Some(Err(error)) => return (Err(error), false),
            Some(Ok(())) => {
                let signal = listener.next().await;
                info!(?signal, "shutdown requested");
            }
            None => {}
        }
        let is_hurried = AtomicBool::new(false);
        let outcome = self
            .stop_all_hurried(grace, async {
                let signal = listener.next().await;
                is_hurried.store(true, Ordering::SeqCst);
                info!(?signal, "second shutdown request, skipping the grace");
            })
            .await;
        (outcome, is_hurried.load(Ordering::SeqCst))
    }

    /// Waits for the operations already admitted to finish, for at most
    /// `grace`, and returns the locks it obtained (kept so nothing else can
    /// start meanwhile) with the names of the resources whose operation did
    /// not finish in time.
    async fn await_operations_in_flight<F: Future<Output = ()>>(
        &self,
        grace: Duration,
        hurry: &mut Hurry<'_, F>,
    ) -> (Vec<OwnedMutexGuard<()>>, Vec<String>) {
        let deadline = Instant::now() + grace;
        let mut names: Vec<&String> = self.nodes.keys().collect();
        names.sort_unstable();

        let mut held = Vec::with_capacity(names.len());
        let mut unlocked = Vec::new();
        for name in names {
            let lock = std::sync::Arc::clone(&self.nodes[name].operation_lock);
            let guard = if hurry.is_hurried {
                lock.try_lock_owned().ok()
            } else {
                tokio::select! {
                    outcome = tokio::time::timeout_at(deadline, lock.clone().lock_owned()) => {
                        outcome.ok()
                    }
                    () = hurry.requested() => lock.try_lock_owned().ok(),
                }
            };
            if let Some(guard) = guard {
                held.push(guard);
            } else {
                warn!(resource = %name, "an operation outlived the shutdown grace");
                unlocked.push(name.clone());
            }
        }
        (held, unlocked)
    }

    /// Stop the container with the full grace, or with none once hurried.
    async fn stop_hurried<F: Future<Output = ()>>(
        &self,
        id: &ResourceId,
        grace: Duration,
        hurry: &mut Hurry<'_, F>,
    ) -> Result<(), RuntimeError> {
        if hurry.is_hurried {
            return self.runtime.stop(id, Duration::ZERO).await;
        }
        tokio::select! {
            result = self.runtime.stop(id, grace) => result,
            () = hurry.requested() => self.runtime.stop(id, Duration::ZERO).await,
        }
    }

    /// Takes one resource down and publishes a terminal status for it.
    ///
    /// The container is removed by name even when no id is known, which
    /// catches one created by a startup that was cancelled before it could
    /// register the id.
    async fn take_down<F: Future<Output = ()>>(
        &self,
        node: &PlanNode,
        grace: Duration,
        hurry: &mut Hurry<'_, F>,
    ) -> Result<(), RuntimeError> {
        let Some(handle) = self.nodes.get(&node.name) else {
            return Ok(());
        };
        let id = lock_ignoring_poison(&handle.container_id).clone();

        let mut failure: Option<RuntimeError> = None;
        if let Some(id) = &id {
            let stop_span = info_span!("stop", resource = %node.name);
            if let Err(source) = self
                .stop_hurried(id, grace, hurry)
                .instrument(stop_span)
                .await
            {
                failure = Some(source);
            }
        }

        // The container is removed even when its stop failed, so one
        // unresponsive container cannot strand the project network. Named
        // volumes are preserved.
        let remove_span = info_span!("remove", resource = %node.name);
        let removal = self
            .runtime
            .remove(&node.container_name(), &node.scope)
            .instrument(remove_span)
            .await;
        let is_removed = removal.is_ok();
        if let Err(source) = removal {
            if id.is_some() {
                failure.get_or_insert(source);
            } else {
                warn!(resource = %node.name, error = %source, "could not remove a container that was never registered");
            }
        }
        if is_removed {
            *lock_ignoring_poison(&handle.container_id) = None;
        }

        if let Some(source) = failure {
            self.publish_failed_stop(handle, &node.name, &source);
            Err(source)
        } else {
            self.publish_stopped(handle, &node.name, id.is_some());
            Ok(())
        }
    }

    /// Publishes `Stopped` for a resource that is down, unless it already
    /// rests in a terminal status and `was_running` says nothing ran.
    fn publish_stopped(&self, handle: &NodeHandle, name: &str, was_running: bool) {
        let status = handle.status_rx.borrow().clone();
        if !was_running && is_terminal(&status) {
            return;
        }
        handle.withdraw_published();
        let _ = handle.status_tx.send(NodeStatus::Stopped);
        let _ = self.event_tx.send(LifecycleEvent::ResourceStopped {
            name: name.to_owned(),
        });
    }

    /// Publishes `Failed` for a resource whose stop or removal failed.
    fn publish_failed_stop(&self, handle: &NodeHandle, name: &str, source: &RuntimeError) {
        let reason = source.to_string();
        handle.withdraw_published();
        let _ = handle.status_tx.send(NodeStatus::Failed {
            reason: reason.clone(),
        });
        let _ = self.event_tx.send(LifecycleEvent::ResourceFailed {
            name: name.to_owned(),
            error: reason,
        });
    }

    /// Last look at a resource whose operation did not finish within the
    /// grace: whatever it registered so far is removed and a terminal status
    /// is published. The operation cleans up after itself once it ends.
    async fn sweep_late_operation(&self, name: &str) {
        let (Some(node), Some(handle)) = (
            self.plan.nodes().iter().find(|node| node.name == name),
            self.nodes.get(name),
        ) else {
            return;
        };
        let _ = self
            .runtime
            .remove(&node.container_name(), &node.scope)
            .await;
        *lock_ignoring_poison(&handle.container_id) = None;
        self.publish_stopped(handle, name, false);
    }

    /// Removes what an operation left running after shutdown began, and
    /// settles the status of its resource.
    ///
    /// Called by an operation that was admitted before the shutdown and ended
    /// after it: it is the only one that knows what it created last.
    pub(super) async fn discard_late_run(&self, name: &str, has_failed: bool) {
        let (Some(node), Some(handle)) = (
            self.plan.nodes().iter().find(|node| node.name == name),
            self.nodes.get(name),
        ) else {
            return;
        };
        handle.abort_exit_watcher();
        let id = lock_ignoring_poison(&handle.container_id).clone();
        if let Some(id) = id {
            let _ = self.runtime.stop(&id, Duration::ZERO).await;
        }
        let _ = self
            .runtime
            .remove(&node.container_name(), &node.scope)
            .await;
        *lock_ignoring_poison(&handle.container_id) = None;
        if has_failed {
            handle.withdraw_published();
        } else {
            self.publish_stopped(handle, name, true);
        }
    }
}
