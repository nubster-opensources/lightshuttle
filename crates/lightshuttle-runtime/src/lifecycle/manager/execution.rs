//! Execution of an admitted operation: bringing resources up in dependency
//! order, taking them down dependents first, and cycling a single one.
//!
//! Everything here runs under the locks of an [`OperationPermit`] and never
//! takes a lock itself, which is what keeps operations from waiting on each
//! other. The set of resources to work on is the one admission computed, read
//! again from the statuses once the locks are held.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{Instrument, info_span, instrument};

use crate::lifecycle::error::LifecycleError;
use crate::lifecycle::manager::admission::STOPPING_LABEL;
use crate::lifecycle::manager::{LifecycleManager, ResolvedDependency, start_one};
use crate::lifecycle::operation::{Operation, OperationPermit};
use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
use crate::runtime::ResourceRuntime;
use crate::sync::lock_ignoring_poison;

/// Grace a resource is given to stop, the same window `stop_all` allows.
const STOP_GRACE: Duration = Duration::from_secs(10);

impl<R: ResourceRuntime + 'static> LifecycleManager<R> {
    /// Run the operation admitted by `permit`, holding its locks for the full
    /// duration.
    ///
    /// Callers obtain `permit` from [`Self::try_begin`]; the convenience
    /// wrapper [`Self::restart_one`] does both in one call for a restart.
    ///
    /// A start brings the requested resource up after the stopped resources
    /// it depends on, then, for a start that reaches below it, the stopped
    /// resources that depend on it. A failure part of the way leaves what has
    /// already started running and what has not started stopped: there is no
    /// rollback. A stop takes the dependents of the resource down before the
    /// resource, and the first resource that fails to stop ends the
    /// operation, leaving the resources it needs running. A restart cycles the
    /// resource alone and leaves its dependents as they are.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleError::ResourceNotFound`] when the permit names a
    /// resource that is no longer in the plan,
    /// [`LifecycleError::InvalidTransition`] when a status moved since
    /// admission, [`LifecycleError::DependencyStopped`] when a dependency that
    /// ended on its own is needed, or a [`LifecycleError::Start`] /
    /// [`LifecycleError::Stop`] variant on runtime failure.
    #[instrument(skip(self, permit), fields(resource = %permit.resource()))]
    pub async fn run_locked(&self, permit: &OperationPermit) -> Result<(), LifecycleError> {
        let resource = permit.resource();
        let operation = permit.operation();
        // A guarded permit carries the work admitted under its locks, and
        // only that work runs: recomputing it here could pull in a resource
        // whose status moved since and that the permit does not lock.
        let work = match permit.work() {
            Some(work) => work.to_vec(),
            None => self.admission(resource, operation)?.work,
        };
        match operation {
            Operation::Start(_) => {
                for name in &work {
                    self.start_node(name).await?;
                }
                Ok(())
            }
            Operation::Stop => {
                for name in &work {
                    self.stop_node(name, name == resource, NodeStatus::Stopped)
                        .await?;
                }
                Ok(())
            }
            Operation::Restart => {
                // Checked again: the dependencies are not locked by a restart
                // and one may have ended since admission.
                self.ensure_dependencies_ready(resource)?;
                // The resource reads as being started again, never as
                // stopped, so a dependent waiting on it keeps waiting instead
                // of giving up on a stopped dependency.
                self.stop_node(resource, false, NodeStatus::Pending).await?;
                self.start_node(resource).await
            }
        }
    }

    /// Refuse a restart whose resource could not come back up.
    ///
    /// A restart takes the resource down before starting it again, so a
    /// dependency that has stopped or failed is checked first: otherwise a
    /// running resource would be stopped only to fail on the way back up.
    /// A dependency still being started by a boot task is not refused; the
    /// start waits for it as usual.
    pub(super) fn ensure_dependencies_ready(&self, resource: &str) -> Result<(), LifecycleError> {
        let node = self
            .plan
            .nodes()
            .iter()
            .find(|node| node.name == resource)
            .ok_or_else(|| LifecycleError::ResourceNotFound(resource.to_owned()))?;
        for dependency in &node.depends_on {
            if matches!(
                self.status_of(dependency)?,
                NodeStatus::Stopped | NodeStatus::Failed { .. }
            ) {
                return Err(LifecycleError::DependencyStopped {
                    resource: resource.to_owned(),
                    dependency: dependency.clone(),
                });
            }
        }
        Ok(())
    }

    /// Run the start sequence of one resource, from the cached manifest
    /// resource, once its dependencies are ready.
    ///
    /// When shutdown began while the operation was in flight, nothing is
    /// started if it had not begun to, and what it started is removed once it
    /// ends: the teardown may already be over by then.
    async fn start_node(&self, name: &str) -> Result<(), LifecycleError> {
        if self.is_admission_closed() {
            self.discard_late_run(name, false).await;
            return Err(LifecycleError::InvalidTransition {
                resource: name.to_owned(),
                status: STOPPING_LABEL.to_owned(),
            });
        }
        let outcome = self.run_start_sequence(name).await;
        if self.is_admission_closed() {
            self.discard_late_run(name, outcome.is_err()).await;
        }
        outcome
    }

    /// The start sequence itself, without the shutdown handling.
    async fn run_start_sequence(&self, name: &str) -> Result<(), LifecycleError> {
        let node = self
            .plan
            .nodes()
            .iter()
            .find(|node| node.name == name)
            .ok_or_else(|| LifecycleError::ResourceNotFound(name.to_owned()))?;
        let handle = self
            .nodes
            .get(name)
            .ok_or_else(|| LifecycleError::ResourceNotFound(name.to_owned()))?;

        *lock_ignoring_poison(&handle.exit_code) = None;
        // Reset to Pending so `start_one` drives the full cycle and the
        // resource reads as being started while it waits for its
        // dependencies.
        let _ = handle.status_tx.send(NodeStatus::Pending);

        let mut dep_status_rxs: HashMap<String, watch::Receiver<NodeStatus>> = HashMap::new();
        let mut dep_outputs_rxs: HashMap<String, watch::Receiver<Option<ResolvedDependency>>> =
            HashMap::new();
        for dep in &node.depends_on {
            let dep_handle = self
                .nodes
                .get(dep)
                .ok_or_else(|| LifecycleError::ResourceNotFound(dep.clone()))?;
            dep_status_rxs.insert(dep.clone(), dep_handle.status_rx.clone());
            dep_outputs_rxs.insert(dep.clone(), dep_handle.outputs_rx.clone());
        }

        start_one(
            name.to_owned(),
            node.resource.clone(),
            node.scope.clone(),
            Arc::clone(&self.runtime),
            handle.clone(),
            dep_status_rxs,
            dep_outputs_rxs,
            self.event_tx.clone(),
            Arc::clone(&self.extra_env),
            Arc::clone(&self.generated_secrets),
            node.start_mode,
        )
        .await
    }

    /// Take one resource down: stop it, remove its container, and forget
    /// everything the run published.
    ///
    /// A resource without a container is left as it is, except the one the
    /// operation was requested on (`requested`): a failed resource that has
    /// nothing left to stop is what a stop asks to clean up, and it becomes
    /// stopped.
    ///
    /// Once the resource is down, its status becomes `status_after`:
    /// [`NodeStatus::Stopped`] for a stop, [`NodeStatus::Pending`] for a
    /// restart, which is about to start it again.
    async fn stop_node(
        &self,
        name: &str,
        requested: bool,
        status_after: NodeStatus,
    ) -> Result<(), LifecycleError> {
        let node = self
            .plan
            .nodes()
            .iter()
            .find(|node| node.name == name)
            .ok_or_else(|| LifecycleError::ResourceNotFound(name.to_owned()))?;
        let handle = self
            .nodes
            .get(name)
            .ok_or_else(|| LifecycleError::ResourceNotFound(name.to_owned()))?;

        // Before anything is stopped, so the exit the stop causes is never
        // read as the resource ending on its own.
        handle.abort_exit_watcher();

        let status = self.status_of(name)?;
        let id = lock_ignoring_poison(&handle.container_id).clone();
        let Some(id) = id else {
            if requested && matches!(status, NodeStatus::Failed { .. }) {
                handle.forget_run();
                let _ = handle.status_tx.send(NodeStatus::Stopped);
                let _ = self.event_tx.send(LifecycleEvent::ResourceStopped {
                    name: name.to_owned(),
                });
            }
            return Ok(());
        };
        if matches!(status, NodeStatus::Stopped) {
            return Ok(());
        }

        let stop_span = info_span!("stop", resource = %name);
        let stopped = self
            .runtime
            .stop(&id, STOP_GRACE)
            .instrument(stop_span)
            .await;
        let outcome = match stopped {
            Ok(()) => {
                let remove_span = info_span!("remove", resource = %name);
                self.runtime
                    .remove(&node.container_name(), &node.scope)
                    .instrument(remove_span)
                    .await
            }
            Err(source) => Err(source),
        };
        if let Err(source) = outcome {
            let reason = source.to_string();
            let _ = handle.status_tx.send(NodeStatus::Failed {
                reason: reason.clone(),
            });
            let _ = self.event_tx.send(LifecycleEvent::ResourceFailed {
                name: name.to_owned(),
                error: reason,
            });
            return Err(LifecycleError::Stop {
                resource: name.to_owned(),
                source,
            });
        }

        handle.forget_run();
        let _ = handle.status_tx.send(status_after);
        let _ = self.event_tx.send(LifecycleEvent::ResourceStopped {
            name: name.to_owned(),
        });
        Ok(())
    }
}
