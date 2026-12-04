//! Strongly-typed model of a LightShuttle manifest.
//!
//! Each sub-module owns one concept from the `lightshuttle.yml` schema.
//! All public types are re-exported here and again at the crate root for
//! ergonomic access via `use lightshuttle_manifest::TypeName`.

/// Container `CMD` override types.
pub mod command;
/// Registry-backed container resource configuration.
pub mod container;
/// Local control-plane dashboard configuration.
pub mod dashboard;
/// Locally-built Dockerfile resource configuration.
pub mod dockerfile;
/// Export target overrides (compose, kubernetes, helm).
pub mod export;
/// Per-resource healthcheck configuration.
pub mod healthcheck;
/// Top-level manifest and project types.
pub mod manifest;
/// Observability section of the manifest.
pub mod observability;
/// Port mapping type.
pub mod port;
/// Scheme of a published port.
pub mod port_scheme;
/// PostgreSQL resource configuration.
pub mod postgres;
/// Native host process resource configuration.
pub mod process;
/// Redis resource configuration.
pub mod redis;
/// Resource kind enumeration.
pub mod resource;
/// When a resource is started by `up`.
pub mod start_mode;
/// Volume persistence specification.
pub mod volume;

pub use command::Command;
pub use container::ContainerConfig;
pub use dashboard::DashboardConfig;
pub use dockerfile::DockerfileConfig;
pub use export::{
    ComposeExport, ComposeResourceExport, ExportConfig, HelmExport, HelmResourceExport,
    ImagePullPolicy, KubernetesExport, KubernetesResourceExport,
};
pub use healthcheck::Healthcheck;
pub use manifest::{Manifest, Project, Version};
pub use observability::{ObservabilityConfig, OtelConfig};
pub use port::{DetailedPortMapping, PortMapping, PortTarget};
pub use port_scheme::PortScheme;
pub use postgres::PostgresConfig;
pub use process::{ProcessConfig, ProcessPort};
pub use redis::RedisConfig;
pub use resource::ResourceKind;
pub use start_mode::StartMode;
pub use volume::Volume;
