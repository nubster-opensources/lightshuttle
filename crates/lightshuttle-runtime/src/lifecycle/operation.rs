//! Lifecycle operations requested on one resource, and the proof of admission
//! that guards them.
//!
//! An operation is admitted all or nothing by
//! [`crate::LifecycleManager::try_begin`], which takes the per-resource lock of
//! every node the operation touches without ever waiting. The returned
//! [`OperationPermit`] is kept alive for the whole operation and handed to
//! [`crate::LifecycleManager::run_locked`]. Dropping it releases every lock.

/// How far a start reaches below the requested resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartScope {
    /// Start the resource, then the stopped resources that depend on it.
    WithDependents,
    /// Start the resource and the stopped dependencies it needs, nothing
    /// below it.
    ResourceOnly,
}

/// A lifecycle operation requested on one resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Start a stopped or failed resource, with the given reach.
    Start(StartScope),
    /// Stop a resource together with every resource that depends on it.
    Stop,
    /// Stop then start a single resource, leaving its dependents running.
    Restart,
}

/// Proof that the caller holds every lock an operation needs.
///
/// Acquired with [`crate::LifecycleManager::try_begin`] and kept alive for the
/// whole operation: dropping it releases the resources for the next
/// operation. While a permit exists, an operation that needs any of the same
/// resources is refused with
/// [`crate::LifecycleError::OperationInProgress`].
///
/// A permit created with [`OperationPermit::unguarded`] carries no lock; it
/// exists so control-plane test doubles and the default
/// [`crate::LifecycleHandle`] implementation can satisfy the permit-passing
/// API without real serialization.
#[derive(Debug)]
pub struct OperationPermit {
    resource: String,
    operation: Operation,
    /// The resources the operation works on, in order, as computed under the
    /// locks. `None` for an unguarded permit, which computes them when run.
    work: Option<Vec<String>>,
    _guards: Vec<tokio::sync::OwnedMutexGuard<()>>,
}

impl OperationPermit {
    /// Name of the resource this permit was admitted for.
    #[must_use]
    pub fn resource(&self) -> &str {
        &self.resource
    }

    /// The operation this permit admits.
    #[must_use]
    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// Build a permit that carries no lock.
    ///
    /// Used by callers that do not serialize operations themselves (the
    /// default [`crate::LifecycleHandle`] methods and test doubles).
    #[must_use]
    pub fn unguarded(resource: impl Into<String>, operation: Operation) -> Self {
        Self {
            resource: resource.into(),
            operation,
            work: None,
            _guards: Vec::new(),
        }
    }

    /// Build a permit holding `guards`, one per locked resource, for the
    /// `work` admitted under them.
    ///
    /// The operation runs exactly `work`: every resource in it is locked, so
    /// nothing outside the permit can be pulled into the operation later.
    pub(super) fn guarded(
        resource: String,
        operation: Operation,
        work: Vec<String>,
        guards: Vec<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Self {
        Self {
            resource,
            operation,
            work: Some(work),
            _guards: guards,
        }
    }

    /// The resources admitted under the locks, in the order the operation
    /// works on them; `None` for an unguarded permit.
    pub(super) fn work(&self) -> Option<&[String]> {
        self.work.as_deref()
    }
}
