//! Lightweight value types exposed by the control plane.
//!
//! Built on demand by [`crate::ManagerHandle`] and surfaced through the
//! [`crate::LifecycleHandle`] trait. The shape is intentionally stable across
//! runtime backends so callers (REST API, dashboard, CLI) never see
//! backend-specific types.
//!
//! [`ResourceView`] is the main carrier: it flattens [`crate::NodeStatus`]
//! into the coarser [`ResourceStatus`] and adds display-friendly fields such
//! as the resolved image reference and a last-error string.

use std::time::SystemTime;

use lightshuttle_manifest::StartMode;
use lightshuttle_spec::PublishedAddress;
use serde::{Deserialize, Serialize};

use crate::lifecycle::status::NodeStatus;

/// Dashboard-friendly view of a single managed resource.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResourceView {
    /// Manifest-declared resource name.
    pub name: String,
    /// Resource kind discriminant (`postgres`, `redis`, `container`, `dockerfile`).
    pub kind: String,
    /// Coarse-grained status suitable for UI rendering.
    pub status: ResourceStatus,
    /// Whether the resource passed its healthcheck.
    pub healthy: bool,
    /// Container image reference, as resolved at start time.
    pub image: String,
    /// Wall-clock time at which the runtime accepted the start request.
    #[cfg_attr(feature = "openapi", schema(value_type = Option<SystemTimeSchema>))]
    pub started_at: Option<SystemTime>,
    /// Last terminal failure reason, when applicable.
    pub last_error: Option<String>,
    /// Addresses at which the resource is reachable from the developer's
    /// machine. Empty until the resource has started, and again once it
    /// has stopped.
    pub addresses: Vec<PublishedAddress>,
    /// When `up` starts this resource, as declared in the manifest.
    pub start: StartMode,
    /// Exit code of the last run that ended on its own. `None` while the
    /// resource has not ended, or when it ended by a signal.
    pub exit_code: Option<i32>,
    /// Whether a start of this resource would also start at least one of its
    /// stopped dependents. Computed by [`crate::ManagerHandle`] from the plan
    /// and the start modes; the dashboard shows "Start only this" when it is
    /// `true`. Not part of the REST representation.
    #[serde(skip)]
    pub has_startable_dependents: bool,
}

impl ResourceView {
    /// Builds a [`ResourceView`] for a resource that has not started: not
    /// healthy, no image, no start time, no error and no address.
    ///
    /// Exists because the struct is `#[non_exhaustive]`: a consumer outside
    /// this crate cannot write a struct literal, and sets the fields it
    /// cares about on the value returned here.
    #[must_use]
    pub fn new(name: String, kind: String, status: ResourceStatus) -> Self {
        Self {
            name,
            kind,
            status,
            healthy: false,
            image: String::new(),
            started_at: None,
            last_error: None,
            addresses: Vec::new(),
            start: StartMode::Automatic,
            exit_code: None,
            has_startable_dependents: false,
        }
    }
}

/// Time elapsed since the Unix epoch, the shape serde gives a system time.
#[cfg(feature = "openapi")]
#[derive(utoipa::ToSchema)]
#[schema(as = SystemTime)]
#[allow(dead_code, reason = "describes the wire shape of a SystemTime only")]
struct SystemTimeSchema {
    /// Whole seconds since the Unix epoch.
    secs_since_epoch: u64,
    /// Sub-second part, in nanoseconds.
    nanos_since_epoch: u32,
}

/// Coarse-grained resource status, derived from [`NodeStatus`] and
/// flattened for UI consumption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ResourceStatus {
    /// Not started yet.
    Pending,
    /// Container is booting up.
    Starting,
    /// Container is up, with or without a green healthcheck.
    Running,
    /// Resource has entered a terminal failure state.
    Failed,
    /// Resource has been stopped on request.
    Stopped,
}

impl From<&NodeStatus> for ResourceStatus {
    fn from(status: &NodeStatus) -> Self {
        match status {
            NodeStatus::Pending => Self::Pending,
            NodeStatus::Starting => Self::Starting,
            NodeStatus::Running | NodeStatus::Healthy => Self::Running,
            NodeStatus::Failed { .. } => Self::Failed,
            NodeStatus::Stopped => Self::Stopped,
        }
    }
}

/// Extract the last error message from a [`NodeStatus`], when terminal.
pub(crate) fn last_error_from(status: &NodeStatus) -> Option<String> {
    match status {
        NodeStatus::Failed { reason } => Some(reason.clone()),
        _ => None,
    }
}
