//! Admission of lifecycle operations: which transitions a status refuses, and
//! which per-resource locks an operation takes.
//!
//! Every operation first computes the resources it touches from the current
//! statuses, takes their locks all or nothing without ever waiting, then
//! computes the set again under the locks. A set that moved between the two
//! reads means another operation or a boot task changed a status in the
//! meantime, and the operation is refused rather than run on a stale plan.

use std::collections::HashSet;
use std::sync::Arc;

use lightshuttle_manifest::StartMode;

use crate::lifecycle::error::LifecycleError;
use crate::lifecycle::manager::LifecycleManager;
use crate::lifecycle::operation::{Operation, OperationPermit, StartScope};
use crate::lifecycle::status::NodeStatus;
use crate::runtime::ResourceRuntime;

/// The resources an operation touches, as computed from the statuses.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Admission {
    /// Resources the operation works on, in the order it works on them: the
    /// stopped resources to start in topological order for a start, the
    /// dependents in reverse topological order then the resource for a stop,
    /// the resource alone for a restart.
    pub(super) work: Vec<String>,
}

impl Admission {
    /// Names of the resources whose locks the operation takes, sorted
    /// alphabetically so every operation takes them in the same order.
    fn lock_names(&self) -> Vec<String> {
        let mut names = self.work.clone();
        names.sort_unstable();
        names
    }
}

/// What a refusal says the resource is doing once shutdown has begun.
pub(super) const STOPPING_LABEL: &str = "stopping";

/// The status in the lowercase form error messages and the control plane use.
pub(super) fn status_label(status: &NodeStatus) -> &'static str {
    match status {
        NodeStatus::Pending => "pending",
        NodeStatus::Starting => "starting",
        NodeStatus::Running | NodeStatus::Healthy => "running",
        NodeStatus::Failed { .. } => "failed",
        NodeStatus::Stopped => "stopped",
    }
}

/// Whether a start may be requested on a resource in this status.
fn accepts_start(status: &NodeStatus) -> bool {
    matches!(status, NodeStatus::Stopped | NodeStatus::Failed { .. })
}

/// Whether a stop or a restart may be requested on a resource in this status.
fn accepts_stop(status: &NodeStatus) -> bool {
    matches!(
        status,
        NodeStatus::Running | NodeStatus::Healthy | NodeStatus::Failed { .. }
    )
}

impl<R: ResourceRuntime + 'static> LifecycleManager<R> {
    /// Admit `operation` on `resource`, taking every lock it needs.
    ///
    /// The returned [`OperationPermit`] must be handed to [`Self::run_locked`]
    /// and kept alive for the whole operation. Dropping it releases the
    /// resources for the next operation. Admission never waits: the locks are
    /// taken all or nothing, in alphabetical order, so two operations can
    /// never deadlock.
    ///
    /// The locks an operation takes are:
    ///
    /// - start: the resource, the stopped dependencies it needs, and, for a
    ///   start that reaches below the resource, the stopped dependents it
    ///   brings up with their own stopped dependencies;
    /// - stop: the resource and every transitive dependent, whatever their
    ///   status, which is what keeps a start of a dependent from racing a stop
    ///   of the resource it needs;
    /// - restart: the resource alone.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleError::ResourceNotFound`] when `resource` is not
    /// part of the plan, [`LifecycleError::OperationInProgress`] when a
    /// resource the operation needs is held by another operation, and
    /// [`LifecycleError::InvalidTransition`] when the status of the resource
    /// refuses the operation, or when shutdown has begun (the status is then
    /// `stopping`, whatever the resource is doing).
    pub fn try_begin(
        &self,
        resource: &str,
        operation: Operation,
    ) -> Result<OperationPermit, LifecycleError> {
        if !self.nodes.contains_key(resource) {
            return Err(LifecycleError::ResourceNotFound(resource.to_owned()));
        }
        if self.is_admission_closed() {
            return Err(LifecycleError::InvalidTransition {
                resource: resource.to_owned(),
                status: STOPPING_LABEL.to_owned(),
            });
        }
        let before = self.admission(resource, operation)?;
        let names = before.lock_names();

        let mut guards = Vec::with_capacity(names.len());
        for name in &names {
            let handle = self
                .nodes
                .get(name)
                .ok_or_else(|| LifecycleError::ResourceNotFound(name.clone()))?;
            let guard = Arc::clone(&handle.operation_lock)
                .try_lock_owned()
                .map_err(|_| LifecycleError::OperationInProgress {
                    resource: name.clone(),
                })?;
            guards.push(guard);
        }

        let after = self.admission(resource, operation)?;
        let admitted = confirm_admission(resource, &before, after)?;
        Ok(OperationPermit::guarded(
            resource.to_owned(),
            operation,
            admitted.work,
            guards,
        ))
    }

    /// Compute, from the statuses as they stand, what `operation` on
    /// `resource` would touch, refusing it when a status says it cannot run.
    pub(super) fn admission(
        &self,
        resource: &str,
        operation: Operation,
    ) -> Result<Admission, LifecycleError> {
        let node = self
            .plan
            .nodes()
            .iter()
            .find(|node| node.name == resource)
            .ok_or_else(|| LifecycleError::ResourceNotFound(resource.to_owned()))?;
        let status = self.status_of(resource)?;
        match operation {
            Operation::Restart => {
                if !accepts_stop(&status) {
                    return Err(invalid_transition(resource, &status));
                }
                // Refused up front, so the caller hears about it before the
                // operation is detached.
                self.ensure_dependencies_ready(resource)?;
                Ok(Admission {
                    work: vec![resource.to_owned()],
                })
            }
            Operation::Stop => {
                if !accepts_stop(&status) {
                    return Err(invalid_transition(resource, &status));
                }
                let dependents = self.plan.dependents_closure(resource);
                for dependent in &dependents {
                    let dependent_status = self.status_of(dependent)?;
                    if matches!(dependent_status, NodeStatus::Pending | NodeStatus::Starting) {
                        return Err(invalid_transition(dependent, &dependent_status));
                    }
                }
                let mut work: Vec<String> = dependents
                    .iter()
                    .rev()
                    .map(|name| (*name).to_owned())
                    .collect();
                work.push(resource.to_owned());
                Ok(Admission { work })
            }
            Operation::Start(scope) => {
                if !accepts_start(&status) {
                    return Err(invalid_transition(resource, &status));
                }
                let work = self.start_work(resource, node.start_mode, scope)?;
                Ok(Admission { work })
            }
        }
    }

    /// The resources a start of `resource` brings up, in topological order.
    ///
    /// The resource itself, the stopped resources below it that the start
    /// reaches (see [`StartScope`]), and, for each of those, the stopped
    /// resources it depends on. A dependency still being started by a boot
    /// task is waited for rather than started again, and one held by another
    /// operation refuses the start.
    fn start_work(
        &self,
        resource: &str,
        start_mode: StartMode,
        scope: StartScope,
    ) -> Result<Vec<String>, LifecycleError> {
        let mut targets: Vec<&str> = vec![resource];
        if scope == StartScope::WithDependents {
            for dependent in self.plan.dependents_closure(resource) {
                if !accepts_start(&self.status_of(dependent)?) {
                    continue;
                }
                if start_mode == StartMode::Automatic && !self.is_automatic(dependent) {
                    continue;
                }
                targets.push(dependent);
            }
        }

        let mut selected: HashSet<&str> = targets.iter().copied().collect();
        for target in &targets {
            for dependency in self.plan.dependencies_closure(target) {
                if selected.contains(dependency) {
                    continue;
                }
                let status = self.status_of(dependency)?;
                if accepts_start(&status) {
                    selected.insert(dependency);
                } else if matches!(status, NodeStatus::Pending | NodeStatus::Starting)
                    && self.is_held(dependency)
                {
                    return Err(LifecycleError::OperationInProgress {
                        resource: dependency.to_owned(),
                    });
                }
            }
        }

        Ok(self
            .plan
            .nodes()
            .iter()
            .map(|node| node.name.as_str())
            .filter(|name| selected.contains(name))
            .map(str::to_owned)
            .collect())
    }

    /// Whether starting `resource` with its dependents would bring up at
    /// least one stopped dependent.
    ///
    /// Reads the same filter the start applies below the resource: an
    /// automatic resource only brings up its automatic dependents, a manual
    /// one brings up all of them. The dashboard offers "Start only this" next
    /// to "Start" exactly when this is `true`, since otherwise the two would
    /// do the same thing.
    pub(crate) fn has_startable_dependents(&self, resource: &str) -> bool {
        let Some(node) = self.plan.nodes().iter().find(|node| node.name == resource) else {
            return false;
        };
        self.plan
            .dependents_closure(resource)
            .into_iter()
            .any(|dependent| {
                let stopped = self
                    .status_of(dependent)
                    .is_ok_and(|status| accepts_start(&status));
                stopped && (node.start_mode == StartMode::Manual || self.is_automatic(dependent))
            })
    }

    /// Current status of a resource of the plan.
    pub(super) fn status_of(&self, resource: &str) -> Result<NodeStatus, LifecycleError> {
        self.nodes
            .get(resource)
            .map(|handle| handle.status_rx.borrow().clone())
            .ok_or_else(|| LifecycleError::ResourceNotFound(resource.to_owned()))
    }

    /// Whether the resource starts by itself when the stack comes up.
    fn is_automatic(&self, resource: &str) -> bool {
        self.plan
            .nodes()
            .iter()
            .find(|node| node.name == resource)
            .is_some_and(|node| node.start_mode == StartMode::Automatic)
    }

    /// Whether an operation currently holds the lock of `resource`.
    fn is_held(&self, resource: &str) -> bool {
        self.nodes
            .get(resource)
            .is_some_and(|handle| handle.operation_lock.try_lock().is_err())
    }
}

/// The error for an operation a status refuses.
fn invalid_transition(resource: &str, status: &NodeStatus) -> LifecycleError {
    LifecycleError::InvalidTransition {
        resource: resource.to_owned(),
        status: status_label(status).to_owned(),
    }
}

/// Keep an admission computed under the locks only if it matches the one the
/// locks were chosen from.
///
/// The locks are taken for `before`. When `after` differs, a status moved in
/// between (a boot task settled, a resource ended on its own) and `after` may
/// name a resource nobody locked, so the operation is refused instead.
fn confirm_admission(
    resource: &str,
    before: &Admission,
    after: Admission,
) -> Result<Admission, LifecycleError> {
    if after == *before {
        Ok(after)
    } else {
        Err(LifecycleError::OperationInProgress {
            resource: resource.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Admission, confirm_admission};
    use crate::lifecycle::error::LifecycleError;

    fn admission(work: &[&str]) -> Admission {
        Admission {
            work: work.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn unchanged_admission_is_kept() {
        let confirmed = confirm_admission(
            "job",
            &admission(&["postgres", "job"]),
            admission(&["postgres", "job"]),
        )
        .expect("an unchanged admission is kept");
        assert_eq!(confirmed, admission(&["postgres", "job"]));
    }

    #[test]
    fn admission_that_moved_under_the_locks_is_refused() {
        let outcome =
            confirm_admission("job", &admission(&["job"]), admission(&["postgres", "job"]));
        assert!(
            matches!(
                &outcome,
                Err(LifecycleError::OperationInProgress { resource }) if resource == "job"
            ),
            "got: {outcome:?}"
        );
    }
}
