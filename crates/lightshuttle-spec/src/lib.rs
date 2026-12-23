//! Manifest-to-container specification resolution for LightShuttle.
//!
//! # Position in the layer graph
//!
//! `lightshuttle-spec` sits between the manifest parsing layer and the
//! execution/export layer:
//!
//! ```text
//! lightshuttle-manifest  (parsing, typed resource declarations)
//!         |
//!         v
//! lightshuttle-spec      (THIS CRATE - resolution, defaults, outputs)
//!         |
//!   +-----+------+
//!   v            v
//! runtime      export
//! ```
//!
//! It depends on `lightshuttle-manifest` and is consumed by
//! `lightshuttle-runtime` and `lightshuttle-export`. It does not depend
//! on any container daemon, so both consumers share a single, consistent
//! resolution without drift.
//!
//! # What resolution does
//!
//! The entry point is [`from_resource`]. Given an instance scope, a
//! resource name, and a [`lightshuttle_manifest::ResourceKind`], it
//! returns a [`ResolvedResource`] that bundles:
//!
//! - A [`ContainerSpec`]: the complete, self-contained description of
//!   the container to launch (image, env vars, ports, volumes,
//!   healthcheck).
//! - A [`ResourceOutputs`] map: the key/value pairs exposed to
//!   dependent resources via `${resources.<name>.<key>}` interpolation
//!   and `LSH_*` environment variables.
//!
//! # Resolved outputs by resource kind
//!
//! | Kind | Keys |
//! |---|---|
//! | `postgres` | `host`, `port`, `database`, `user`, `password`, `url` |
//! | `redis` | `host`, `port`, `password`, `url` |
//! | `container` / `dockerfile` | `host`, `ports` (comma-separated) |
//!
//! # Errors
//!
//! Resolution fails with a [`SpecError`] when a port mapping, volume
//! string, or healthcheck duration in the manifest is structurally
//! invalid.

#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::expect_used, clippy::unwrap_used))]

mod consumer;
mod error;
mod generated_secret;
mod instance;
mod managed_volume;
mod process_spec;
mod published_address;
mod resource_spec;
mod spec;

pub use crate::consumer::{
    ConsumerKind, HOST_GATEWAY_NAME, LOOPBACK_ADDRESS, outputs_for_consumer,
    outputs_for_consumer_with_published,
};
pub use crate::error::{Result, SpecError};
pub use crate::generated_secret::pin_generated_secrets;
pub use crate::instance::{
    BranchRef, CanonicalWorktree, Instance, InstanceKey, InstanceKeyError, InstanceScope,
    LABEL_INSTANCE, LABEL_PROJECT, LABEL_RESOURCE, LABEL_STACK, LABEL_WORKTREE,
    MAX_INSTANCE_KEY_LENGTH, WorktreePathError,
};
pub use crate::managed_volume::{MANAGED_VOLUME_PREFIX, managed_volume_name};
pub use crate::process_spec::ProcessSpec;
pub use crate::published_address::{PublishedAddress, published_addresses};
pub use crate::resource_spec::ResourceSpec;
pub use crate::spec::{
    Argument, ContainerSpec, HealthcheckSpec, ImageSource, PortBinding, ResolvedResource,
    ResourceOutputs, SENSITIVE_OUTPUTS, VolumeBinding, VolumeSource, declared_host_ports,
    from_resource, from_resource_on_host, image_label, lower_spec,
};
pub use lightshuttle_manifest::PortScheme;
