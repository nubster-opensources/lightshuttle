#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::expect_used, clippy::unwrap_used))]
//! Container runtime backends and lifecycle manager for LightShuttle.
//!
//! # Crate placement in the stack
//!
//! ```text
//! lightshuttle-spec      (domain types, ContainerSpec)
//! lightshuttle-manifest  (YAML parsing, interpolation)
//!         |
//! lightshuttle-runtime   <-- this crate
//!         |
//! lightshuttle-control   (REST/HTTP control plane)
//! lightshuttle-otel      (OpenTelemetry instrumentation)
//! ```
//!
//! This crate depends on `lightshuttle-spec` (for [`ContainerSpec`] and
//! related domain types) and `lightshuttle-manifest` (for parsed manifests
//! fed into [`LifecyclePlan::from_manifest`]). It is consumed by
//! `lightshuttle-control` (the control plane) and `lightshuttle-otel`.
//!
//! # Core abstractions
//!
//! ## [`ResourceRuntime`] trait
//!
//! The narrow abstraction that hides every daemon-specific detail.
//! The lifecycle manager calls only the methods declared by this trait.
//! [`DockerRuntime`] is the first concrete implementation, backed by the
//! `bollard` crate. Tests and downstream crates use [`testkit::MockRuntime`]
//! as a drop-in replacement that requires no Docker daemon.
//!
//! ## [`HostRuntime`]
//!
//! The runtime the CLI drives. It routes `process` resources to
//! [`ProcessRuntime`] (native, supervised, and recorded in a per-project
//! registry beside the manifest) and every other resource to
//! [`DockerRuntime`]. The container daemon is connected only when a container
//! needs it, so a project made only of processes runs without a daemon.
//!
//! ## [`LifecyclePlan`]
//!
//! Computed from a parsed manifest by [`LifecyclePlan::from_manifest`].
//! Performs a topological sort (Kahn's algorithm) over the declared
//! `depends_on` graph so the manager can start independent branches in
//! parallel and block each resource until its dependencies are ready.
//!
//! ## [`LifecycleManager`]
//!
//! Orchestrates the full `up` and `down` lifecycle:
//!
//! 1. Starts every resource in topological order, independent branches in
//!    parallel, via `tokio::spawn`.
//! 2. Waits for each container to pass its healthcheck (or to reach
//!    [`ContainerStatus::Running`] when no healthcheck is declared).
//! 3. Publishes [`LifecycleEvent`] on a broadcast channel so the CLI,
//!    dashboard, and REST layer can observe progress.
//! 4. On `SIGINT` or `SIGTERM` (see [`LifecycleManager::run_until_signal`]),
//!    stops all resources in reverse topological order, sends `SIGTERM` and
//!    then `SIGKILL` after the configured grace window, and tears down the
//!    per-project bridge network.
//!
//! # Quick start (no Docker daemon)
//!
//! ```rust,no_run
//! use std::collections::HashMap;
//! use std::time::Duration;
//!
//! use lightshuttle_manifest::Manifest;
//! use lightshuttle_runtime::{LifecyclePlan, LifecycleManager, DockerRuntime};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let yaml = r#"
//! project:
//!   name: myapp
//! resources:
//!   db:
//!     postgres:
//!       version: "16"
//! "#;
//!
//! let manifest = Manifest::parse(yaml)?;
//! let plan = LifecyclePlan::from_manifest(&manifest)?;
//! let runtime = DockerRuntime::connect()?;
//! let (manager, _events) = LifecycleManager::new(plan, runtime);
//!
//! // Blocks until SIGINT/SIGTERM, then tears the stack down cleanly.
//! manager.run_until_signal(Duration::from_secs(30)).await?;
//! # Ok(())
//! # }
//! ```
//!
//! See `docs/spec/manifest-v0.md` in the main repository for the full
//! manifest specification.

pub use crate::docker::{
    DockerRuntime, LABEL_MANAGED_VOLUME, LABEL_PROJECT, LABEL_RESOURCE, ManagedContainer,
    resources_of_managed_volumes,
};
pub use crate::error::{Result, RuntimeError};
pub use crate::host_runtime::HostRuntime;
pub use crate::instance_listing::ListedInstance;
pub use crate::instance_sweep::{
    InstanceInventory, SweepFailure, SweepPassOutcome, SweepPolicy, SweepReport, sweep_instance,
    sweep_instance_observed,
};
#[allow(deprecated)]
pub use crate::instance_sweep::{sweep_project, sweep_project_observed};
pub use crate::lifecycle::{
    EnvReport, EnvSource, EnvVarReport, EnvVarStatus, FileGeneratedSecretStore, GeneratedPassword,
    GeneratedSecretStore, InMemoryGeneratedSecretStore, LifecycleError, LifecycleEvent,
    LifecycleHandle, LifecycleHandleError, LifecycleManager, LifecyclePlan, ManagerHandle,
    NodeStatus, Operation, OperationPermit, PlanNode, ResourceStatus, ResourceView,
    ShutdownListener, ShutdownSignal, StartScope,
};
pub use crate::managed_volume::ManagedVolume;
pub use crate::process::{
    BIND_ADDRESS_VARIABLE, ProcessExit, ProcessLogBuffer, ProcessRecord, ProcessRegistry,
    ProcessRuntime, RecordedProcess, RunningProcess, SupervisorIdentity, SupervisorLock,
    SupervisorLockError, SupervisorStatus,
};
pub use crate::runtime::{
    ContainerStatus, LogChunk, LogChunkStream, LogStream, PublishedPort, ResourceId,
    ResourceRuntime,
};
pub use crate::state_directory::{ensure_project_state_directory, ensure_state_directory};
pub use crate::volume_discard::DiscardedVolumes;
pub use lightshuttle_spec::{
    Argument, ConsumerKind, ContainerSpec, HOST_GATEWAY_NAME, HealthcheckSpec, ImageSource,
    InstanceKey, InstanceScope, LOOPBACK_ADDRESS, PortBinding, PortScheme, ProcessSpec,
    PublishedAddress, ResolvedResource, ResourceOutputs, ResourceSpec, SpecError, VolumeBinding,
    VolumeSource, from_resource, outputs_for_consumer,
};

mod build_context;
mod build_session;
mod docker;
mod error;
mod health_status;
mod host_reachability;
mod host_runtime;
mod instance_listing;
mod instance_sweep;
mod lifecycle;
mod managed_volume;
mod process;
mod published_ports;
mod removal_outcome;
mod runtime;
mod state_directory;
mod sync;
mod volume_discard;

/// In-memory [`ResourceRuntime`] and supporting helpers for tests.
///
/// See [`testkit::MockRuntime`] for the main type.
pub mod testkit;
