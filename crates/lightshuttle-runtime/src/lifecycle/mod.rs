//! Lifecycle coordination: plan building, orchestration, events, and views.
//!
//! This module re-exports the public surface of several submodules:
//!
//! - [`LifecyclePlan`] / [`PlanNode`]: topologically sorted execution plan
//!   derived from a parsed manifest.
//! - [`LifecycleManager`]: orchestrates startup, supervision, and shutdown
//!   on top of any [`crate::ResourceRuntime`].
//! - [`LifecycleHandle`] / [`ManagerHandle`]: backend-agnostic handle used by
//!   the control plane to query and control a running stack.
//! - [`LifecycleEvent`] / [`NodeStatus`]: status types broadcast to subscribers.
//! - [`ResourceView`] / [`ResourceStatus`]: coarse-grained UI-friendly view.
//! - [`EnvReport`] / [`EnvVarReport`] / [`EnvSource`] / [`EnvVarStatus`]:
//!   environment variable resolution report used by the preflight check and
//!   the `lightshuttle secrets check` subcommand.
//! - [`LifecycleError`] / [`LifecycleHandleError`]: error types for the
//!   lifecycle layer.

pub use crate::lifecycle::env_report::{EnvReport, EnvSource, EnvVarReport, EnvVarStatus};
pub use crate::lifecycle::error::LifecycleError;
pub use crate::lifecycle::file_generated_secret_store::FileGeneratedSecretStore;
pub use crate::lifecycle::generated_secret_store::{
    GeneratedPassword, GeneratedSecretStore, InMemoryGeneratedSecretStore,
};
pub use crate::lifecycle::handle::{LifecycleHandle, LifecycleHandleError, ManagerHandle};
pub use crate::lifecycle::manager::LifecycleManager;
pub use crate::lifecycle::operation::{Operation, OperationPermit, StartScope};
pub use crate::lifecycle::plan::{LifecyclePlan, PlanNode};
pub use crate::lifecycle::shutdown_listener::{ShutdownListener, ShutdownSignal};
pub use crate::lifecycle::status::{LifecycleEvent, NodeStatus};
pub use crate::lifecycle::view::{ResourceStatus, ResourceView};

mod env_report;
mod error;
mod file_generated_secret_store;
mod generated_secret_store;
mod handle;
mod health_budget;
mod manager;
mod operation;
mod persistent_data;
mod plan;
mod shutdown_listener;
mod status;
mod view;
