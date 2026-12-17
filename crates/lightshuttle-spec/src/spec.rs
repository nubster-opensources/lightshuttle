//! Self-contained container specification, derived from a manifest
//! resource declaration.
//!
//! This module contains the resolved types consumed by
//! `lightshuttle-runtime` and `lightshuttle-export`, together with the
//! private resolution helpers that apply v0 defaults. The public entry
//! point is [`from_resource`].

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;
use std::time::Duration;

use crate::consumer::HOST_GATEWAY_NAME;
use crate::instance::InstanceScope;
use crate::process_spec::ProcessSpec;
use crate::resource_spec::ResourceSpec;
use indexmap::IndexMap;
use lightshuttle_manifest::canonical::{
    MappingSource, VolumeMapping, encode_path_segment, encode_userinfo,
};
use lightshuttle_manifest::{
    Command, ContainerConfig, DockerfileConfig, Healthcheck, PortMapping, PortScheme, PortTarget,
    PostgresConfig, ProcessConfig, ProcessPort, RedisConfig, ResourceKind, Volume,
};

use crate::error::{Result, SpecError};

/// Key/value properties that a managed resource exposes to its
/// dependents.
///
/// The map is ordered by insertion order (backed by [`indexmap::IndexMap`])
/// so that export serializers produce deterministic output.
///
/// # Key conventions (manifest-v0)
///
/// | Resource kind | Available keys |
/// |---|---|
/// | `postgres` | `host`, `port`, `database`, `user`, `password`, `url` |
/// | `redis` | `host`, `port`, `password`, `url` |
/// | `container` / `dockerfile` | `host`, `ports` (comma-separated list) |
///
/// These keys are surfaced at runtime as `LSH_<RESOURCE>_<KEY>` env
/// vars and substituted into `${resources.<name>.<key>}` expressions
/// in sibling resource declarations.
///
/// # Example
///
/// ```rust
/// use lightshuttle_spec::ResourceOutputs;
///
/// let mut outputs = ResourceOutputs::new();
/// outputs.insert("host".into(), "myproject_db".into());
/// outputs.insert("port".into(), "5432".into());
///
/// assert_eq!(outputs["host"], "myproject_db");
/// ```
pub type ResourceOutputs = IndexMap<String, String>;

/// Output properties that carry a credential and must never be exported in
/// clear.
///
/// The export pipeline consults this list to decide which
/// `${resources.<name>.<property>}` references must land on a secret
/// environment key, and to refuse them anywhere else.
pub const SENSITIVE_OUTPUTS: &[&str] = &["password", "url"];

/// A [`ContainerSpec`] bundled with the [`ResourceOutputs`] the
/// resource exposes to its dependents at runtime.
///
/// Produced by [`from_resource`] and consumed by both
/// `lightshuttle-runtime` (to launch the container) and
/// `lightshuttle-export` (to emit a Compose/Helm artifact).
///
/// # Example
///
/// ```rust,no_run
/// use lightshuttle_manifest::{PostgresConfig, ResourceKind};
/// use lightshuttle_spec::{InstanceScope, from_resource};
///
/// // Resolve a postgres resource declared in a manifest.
/// let kind = ResourceKind::Postgres(PostgresConfig::default());
/// let scope = InstanceScope::primary("myproject");
/// let resolved = from_resource(&scope, "db", &kind).unwrap();
///
/// // The spec carries the container description.
/// assert_eq!(resolved.spec.resource(), "db");
/// // The outputs expose the connection URL to dependents.
/// assert!(resolved.outputs.contains_key("url"));
/// ```
#[derive(Debug, Clone)]
pub struct ResolvedResource {
    /// Specification consumed by the runtime and the export pipeline to
    /// describe what to launch, by nature of resource.
    pub spec: ResourceSpec,
    /// Key/value properties exposed to dependents, resolved into
    /// `LSH_*` env vars and substituted into
    /// `${resources.<name>.<property>}` expressions.
    pub outputs: ResourceOutputs,
}

const DEFAULT_PG_VERSION: &str = "16";
const DEFAULT_PG_USER: &str = "postgres";
/// Port a managed PostgreSQL listens on inside its container, whatever host
/// port it is published on. Also the default host port.
pub(crate) const POSTGRES_CONTAINER_PORT: u16 = 5432;
const DEFAULT_REDIS_VERSION: &str = "7";
/// Port a managed Redis listens on inside its container, whatever host port
/// it is published on. Also the default host port.
pub(crate) const REDIS_CONTAINER_PORT: u16 = 6379;
const HEALTHCHECK_DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const HEALTHCHECK_DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTHCHECK_DEFAULT_RETRIES: u32 = 5;
const HEALTHCHECK_DEFAULT_START_PERIOD: Duration = Duration::from_secs(5);

/// Self-contained description of a container to start, derived from a
/// manifest resource declaration.
///
/// All fields are fully resolved: defaults have been applied, optional
/// values materialised, and duration strings parsed. Consumers (the
/// runtime and the export pipeline) can use this struct directly
/// without any further resolution.
///
/// Produced by [`from_resource`] when resolving a manifest, or built
/// directly via [`ContainerSpec::new`] by consumers that synthesize a
/// spec themselves.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct ContainerSpec {
    /// Container name, of the form `<effective name>_<resource>`.
    ///
    /// Used as the actual container name when starting the container.
    /// Other containers reach it through the resource name, its network
    /// alias.
    pub name: String,
    /// Instance of the stack this container belongs to.
    scope: InstanceScope,
    /// Resource name as declared in the manifest.
    ///
    /// Attached as a container label so that the CLI can address a
    /// single resource by name within a project.
    pub resource: String,
    /// How the container image is obtained: pulled from a registry or
    /// built locally from a Dockerfile.
    pub image: ImageSource,
    /// Environment variables to inject into the container at startup.
    pub env: HashMap<String, String>,
    /// Environment keys explicitly marked sensitive by the manifest.
    ///
    /// Values remain in `env` for runtime injection. Exporters use this set
    /// to redact them from generated artifacts without relying on key-name
    /// heuristics.
    pub secret_env_keys: BTreeSet<String>,
    /// Host-to-container port bindings to publish.
    pub ports: Vec<PortBinding>,
    /// Volume and bind-mount mappings to attach.
    pub volumes: Vec<VolumeBinding>,
    /// Optional override for the image `ENTRYPOINT`, the executable the
    /// container runs.
    ///
    /// A `Command::Single` string is wrapped as `["sh", "-c", ...]`;
    /// a `Command::Args` list is passed through as-is. A manifest never
    /// combines a `Command::Single` entrypoint with a `command`: under
    /// `sh -c` the first extra argument binds to `$0`, so the `command`
    /// would be silently dropped, and manifest validation rejects it.
    /// `None` leaves the image entrypoint in place. A resolver built
    /// from a manifest declaration only ever produces
    /// [`Argument::Literal`] elements here;
    /// [`Argument::Secret`] is reserved for a generated command such as
    /// redis's `--requirepass`.
    pub entrypoint: Option<Vec<Argument>>,
    /// Optional command that overrides the image default `CMD`.
    ///
    /// Appended after the entrypoint. It is never paired with a
    /// `Command::Single` entrypoint (see [`Self::entrypoint`]).
    ///
    /// A `Command::Single` string is wrapped as `["sh", "-c", ...]`;
    /// a `Command::Args` list is passed through as-is. A resolver built
    /// from a manifest declaration only ever produces [`Argument::Literal`]
    /// elements here; [`Argument::Secret`] is reserved for a generated
    /// command such as redis's `--requirepass`.
    pub command: Option<Vec<Argument>>,
    /// Optional healthcheck. For `postgres` and `redis`, a sensible
    /// default is injected when the manifest omits one.
    pub healthcheck: Option<HealthcheckSpec>,
    /// Optional working directory override inside the container.
    pub working_dir: Option<String>,
}

impl ContainerSpec {
    /// Builds a [`ContainerSpec`] with no env, ports, volumes, entrypoint,
    /// command, healthcheck or working directory.
    ///
    /// Intended for consumers that synthesize a spec directly rather than
    /// resolving one from a manifest via [`from_resource`]. Callers set the
    /// remaining fields as needed.
    #[must_use]
    pub fn new(name: String, scope: InstanceScope, resource: String, image: ImageSource) -> Self {
        Self {
            name,
            scope,
            resource,
            image,
            env: HashMap::new(),
            secret_env_keys: BTreeSet::new(),
            ports: Vec::new(),
            volumes: Vec::new(),
            entrypoint: None,
            command: None,
            healthcheck: None,
            working_dir: None,
        }
    }

    /// Instance of the stack this container belongs to.
    ///
    /// Its effective name is attached as a container label so that
    /// `lightshuttle ps` and `lightshuttle down` can filter by instance.
    #[must_use]
    pub fn scope(&self) -> &InstanceScope {
        &self.scope
    }
}

/// How the container image is obtained.
///
/// Produced during resolution and consumed by the runtime (to decide
/// whether to call `docker pull` or `docker build`) and by the export
/// pipeline (to emit the correct Compose `image` or `build` stanza).
///
/// # Example
///
/// ```rust
/// use lightshuttle_spec::ImageSource;
/// use std::collections::HashMap;
///
/// // A pre-built image pulled from a registry.
/// let pulled = ImageSource::Pull("postgres:16-alpine".into());
///
/// // An image built locally from a Dockerfile.
/// let built = ImageSource::Build {
///     context: ".".into(),
///     dockerfile: "Dockerfile".into(),
///     build_args: HashMap::new(),
///     target: None,
///     tag: "lightshuttle/myproject_app:dev".into(),
/// };
/// ```
#[derive(Debug, Clone)]
pub enum ImageSource {
    /// Pull the named image reference from a registry.
    ///
    /// The inner `String` is a fully qualified image reference such as
    /// `postgres:16-alpine` or `ghcr.io/org/image:tag`.
    Pull(String),
    /// Build the image locally from a Dockerfile.
    ///
    /// The runtime calls `docker build` (or equivalent) with these
    /// parameters before starting the container.
    Build {
        /// Build context directory, relative to the manifest file.
        context: String,
        /// Dockerfile path within `context`.
        dockerfile: String,
        /// Build-time `--build-arg` key/value pairs.
        build_args: HashMap<String, String>,
        /// Optional multi-stage `--target` stage name.
        target: Option<String>,
        /// Tag applied to the resulting image (e.g.
        /// `lightshuttle/<project>_<resource>:dev`).
        tag: String,
    },
}

/// Host-to-container port binding resolved from the manifest.
///
/// Corresponds to the `-p` / `--publish` Docker flag. The manifest
/// supports three forms:
///
/// | Manifest form | Result |
/// |---|---|
/// | `8080` (short) | `container_port = 8080`, `host_port = 8080`, no address |
/// | `"8080:80"` | `host_port = 8080`, `container_port = 80` |
/// | `"127.0.0.1:8080:80"` | as above plus `host_address = Some("127.0.0.1")` |
///
/// # Example
///
/// ```rust
/// use lightshuttle_spec::PortBinding;
///
/// use lightshuttle_spec::PortScheme;
///
/// let binding = PortBinding::new(80, Some("127.0.0.1".into()), 8080, PortScheme::Http);
/// assert_eq!(binding.host_port, 8080);
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortBinding {
    /// Port exposed by the container.
    pub container_port: u16,
    /// Optional host interface to bind to. When `None` the runtime
    /// binds to all interfaces (`0.0.0.0`).
    pub host_address: Option<String>,
    /// Port published on the host. Mirrors `container_port` when the
    /// short integer form is used in the manifest.
    pub host_port: u16,
    /// Scheme under which the published address is presented, already
    /// resolved from the declaration and the container port.
    pub scheme: PortScheme,
}

impl PortBinding {
    /// Builds a [`PortBinding`] from its parts.
    ///
    /// Exists because the struct is `#[non_exhaustive]`: a consumer outside
    /// this crate cannot write a struct literal.
    #[must_use]
    pub fn new(
        container_port: u16,
        host_address: Option<String>,
        host_port: u16,
        scheme: PortScheme,
    ) -> Self {
        Self {
            container_port,
            host_address,
            host_port,
            scheme,
        }
    }
}

/// Whether a resource kind may be presented as a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkPolicy {
    /// `container`, `dockerfile` and `process`: the scheme is declared, or
    /// derived from the container port.
    Web,
    /// `postgres` and `redis`: a database is never a link, whatever the port.
    NeverLinked,
}

/// Resolves the scheme of a published port.
///
/// `postgres` and `redis` always resolve to [`PortScheme::Tcp`]. Otherwise
/// the declared scheme wins, then `https` on 443 and 8443, then `http`.
fn resolve_scheme(
    declared: Option<PortScheme>,
    container_port: u16,
    policy: LinkPolicy,
) -> PortScheme {
    match policy {
        LinkPolicy::NeverLinked => PortScheme::Tcp,
        LinkPolicy::Web => declared.unwrap_or(if matches!(container_port, 443 | 8443) {
            PortScheme::Https
        } else {
            PortScheme::Http
        }),
    }
}

/// Volume or bind-mount mapping resolved from the manifest.
///
/// Covers the three forms supported by the manifest `volumes` list:
/// named volumes (`data:/var/lib/data`), host bind-mounts
/// (`./src:/app` or `/abs/path:/app`), and the implicit anonymous
/// volume injected for `postgres` and `redis` when no explicit volume
/// is declared.
///
/// # Example
///
/// ```rust
/// use lightshuttle_spec::{VolumeBinding, VolumeSource};
///
/// let named = VolumeBinding {
///     source: VolumeSource::Named("pgdata".into()),
///     target: "/var/lib/postgresql/data".into(),
/// };
/// let bind = VolumeBinding {
///     source: VolumeSource::HostPath("./src".into()),
///     target: "/app".into(),
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeBinding {
    /// Origin of the volume content.
    pub source: VolumeSource,
    /// Absolute path of the mount point inside the container.
    pub target: String,
}

/// Origin of the content mounted into the container.
///
/// Determines how the runtime creates the volume and whether it
/// survives container removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeSource {
    /// Bind-mount from a host path (starts with `.` or `/` in the
    /// manifest).
    ///
    /// The inner `String` is the path as written in the manifest,
    /// relative or absolute.
    HostPath(String),
    /// Named volume managed by the container runtime.
    ///
    /// The inner `String` is the volume name (no `.` or `/` prefix).
    /// Template-unsafe characters (`{`, `}`) are rejected during
    /// resolution.
    Named(String),
    /// Anonymous volume whose lifetime is tied to the container.
    ///
    /// Injected automatically for `postgres` and `redis` when the
    /// manifest sets `volume: true` or omits the field entirely.
    Anonymous,
}

/// Healthcheck resolved from the manifest, with duration strings
/// already parsed into [`std::time::Duration`] values.
///
/// For `postgres` resources the default test is
/// `["CMD", "pg_isready", "-U", <user>]`. For `redis` it is
/// `["CMD-SHELL", "redis-cli ping | grep -q PONG"]`, which fails
/// whenever the answer is not `PONG` (`redis-cli` exits 0 on `NOAUTH`);
/// a password reaches it through the `REDISCLI_AUTH` environment key,
/// never through the probe arguments. Generic `container` and
/// `dockerfile` resources have no default: the manifest must provide
/// one explicitly if a healthcheck is needed.
///
/// Default timing values when the manifest omits them:
/// `interval = 5s`, `timeout = 3s`, `retries = 5`,
/// `start_period = 5s`.
///
/// # Example
///
/// ```rust
/// use lightshuttle_spec::HealthcheckSpec;
/// use std::time::Duration;
///
/// let hc = HealthcheckSpec {
///     test: vec!["CMD".into(), "pg_isready".into(), "-U".into(), "postgres".into()],
///     interval: Duration::from_secs(5),
///     timeout: Duration::from_secs(3),
///     retries: 5,
///     start_period: Duration::from_secs(5),
/// };
/// assert_eq!(hc.retries, 5);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthcheckSpec {
    /// Command the runtime runs to probe container health.
    ///
    /// The first element is typically `"CMD"` or `"CMD-SHELL"` as per
    /// the Docker healthcheck specification.
    pub test: Vec<String>,
    /// Time between consecutive health checks.
    pub interval: Duration,
    /// Maximum wall-clock time a single check invocation may take.
    pub timeout: Duration,
    /// Number of consecutive failures before the container is
    /// considered unhealthy.
    pub retries: u32,
    /// Grace period after container start before health checks begin.
    pub start_period: Duration,
}

/// Resolve a manifest resource declaration into a [`ResolvedResource`].
///
/// This is the single entry point into `lightshuttle-spec`. It
/// dispatches on `kind` and applies all v0 defaults:
///
/// - **Image**: falls back to the official Alpine image for the
///   declared version (e.g. `postgres:16-alpine`, `redis:7-alpine`).
/// - **Database name** (`postgres`): defaults to `resource_name`.
/// - **User** (`postgres`): defaults to `"postgres"`.
/// - **Password**: generated with a 24-character CSPRNG-backed
///   alphabet when absent from the manifest.
/// - **Ports**: uses the canonical default port for `postgres`
///   (5432) and `redis` (6379).
/// - **Healthcheck**: injects `pg_isready` / `redis-cli ping | grep -q PONG` when
///   the manifest omits a healthcheck for managed services.
///
/// The container name is always `<effective name>_<resource_name>`, where the
/// effective name is the project for the primary instance and
/// `<project>.<key>` for a fork. Dependants reach the resource through its
/// name, the network alias. In a fork every host port is published as `0`,
/// and every named volume is renamed through the scope.
///
/// # Errors
///
/// Returns [`crate::SpecError::InvalidSpec`] when a port mapping,
/// volume string, or duration in the manifest is syntactically invalid.
///
/// # Example
///
/// ```rust,no_run
/// use lightshuttle_manifest::{PostgresConfig, ResourceKind};
/// use lightshuttle_spec::{InstanceScope, from_resource};
///
/// let kind = ResourceKind::Postgres(PostgresConfig::default());
/// let resolved = from_resource(&InstanceScope::primary("acme"), "db", &kind).unwrap();
///
/// // Container name follows the `<project>_<resource>` convention.
/// assert_eq!(resolved.spec.name(), "acme_db");
/// // Dependants reach it by its resource name, the network alias.
/// assert_eq!(resolved.outputs["host"], "db");
/// // A connection URL is always present for postgres.
/// assert!(resolved.outputs["url"].starts_with("postgres://"));
/// ```
pub fn from_resource(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
) -> Result<ResolvedResource> {
    resolve(
        scope,
        resource_name,
        kind,
        resource_name,
        PortView::Container,
    )
}

/// Lowers a resource to the spec the runtime starts, without the outputs a
/// dependant reads.
///
/// This is what a consumer calls to start a resource of its own. The outputs
/// of [`from_resource`] are a rendering for others, and in a fork a process
/// has none to give before its port is reserved; asking for the spec alone
/// keeps a start from depending on them.
///
/// # Errors
///
/// Returns the same [`SpecError`] as [`from_resource`] when the manifest
/// declaration is structurally invalid.
pub fn lower_spec(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
) -> Result<ResourceSpec> {
    let lowered = match kind {
        ResourceKind::Process(config) => {
            refuse_port_variable_in_fork(scope, resource_name, config)?;
            spec_process(
                scope.container_name(resource_name),
                scope,
                resource_name,
                config,
            )
        }
        _ => resolve(
            scope,
            resource_name,
            kind,
            resource_name,
            PortView::Container,
        )?,
    };
    Ok(lowered.spec)
}

/// Host ports `kind` declares, as the primary instance would publish them.
///
/// A container or Dockerfile resource lists the host side of each of its port
/// mappings, a managed database its `port` or the default of its engine, and a
/// process its `port`. A declaration that cannot be read is skipped: lowering
/// reports it with its own diagnostic.
///
/// A fork reserves its ports away from the union of these over the whole
/// manifest, because the primary instance may be using any of them.
#[must_use]
pub fn declared_host_ports(kind: &ResourceKind) -> Vec<u16> {
    match kind {
        ResourceKind::Postgres(config) => {
            vec![config.port.unwrap_or(POSTGRES_CONTAINER_PORT)]
        }
        ResourceKind::Redis(config) => vec![config.port.unwrap_or(REDIS_CONTAINER_PORT)],
        ResourceKind::Container(config) => host_ports_of(&config.ports),
        ResourceKind::Dockerfile(config) => host_ports_of(&config.ports),
        ResourceKind::Process(config) => config
            .port
            .as_ref()
            .map(ProcessPort::number)
            .into_iter()
            .collect(),
    }
}

fn host_ports_of(mappings: &[PortMapping]) -> Vec<u16> {
    mappings
        .iter()
        .filter_map(|mapping| parse_port_mapping(mapping).ok())
        .map(|binding| binding.host_port)
        .collect()
}

/// Refuses a process that declares a port and sets `PORT` itself, in an
/// instance that remaps host ports.
///
/// The reserved port reaches a fork process through `PORT`. A declared `PORT`
/// would replace it, so the process would listen on a port nothing reserved.
/// Names are case-insensitive on Windows, so `port` is a declaration there.
fn refuse_port_variable_in_fork(
    scope: &InstanceScope,
    resource_name: &str,
    config: &ProcessConfig,
) -> Result<()> {
    let sets_port_variable = config.env.keys().any(|key| {
        if cfg!(windows) {
            key.eq_ignore_ascii_case("PORT")
        } else {
            key == "PORT"
        }
    });
    if scope.remaps_host_ports() && config.port.is_some() && sets_port_variable {
        return Err(SpecError::PortVariableInFork {
            resource: resource_name.to_owned(),
        });
    }
    Ok(())
}

/// Resolves a resource as [`from_resource`] does, with `host` (and every
/// output built from it, such as `url`) set to `service_host` instead of
/// the resource name.
///
/// The export pipeline calls this instead of [`from_resource`] because the
/// hostname a deployment target reaches a service through is not always the
/// resource name: Compose indexes services by their manifest name,
/// Kubernetes and Helm by a generated DNS name.
///
/// # Errors
///
/// Returns the same [`SpecError`] as [`from_resource`] when the manifest
/// declaration is structurally invalid.
pub fn from_resource_on_host(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
    service_host: &str,
) -> Result<ResolvedResource> {
    resolve(
        scope,
        resource_name,
        kind,
        service_host,
        PortView::Container,
    )
}

/// Resolves a managed resource for a native process on the host: `host` is
/// `service_host` and the address outputs carry the port published on the
/// host instead of the port inside the container.
///
/// `published_port` is the host port the daemon really bound, read back after
/// the start. It replaces the declared one when given: the declared port of a
/// fork belongs to the primary instance.
pub(crate) fn from_resource_for_native_process(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
    service_host: &str,
    published_port: Option<u16>,
) -> Result<ResolvedResource> {
    resolve(
        scope,
        resource_name,
        kind,
        service_host,
        PortView::Host { published_port },
    )
}

/// Which port of a managed resource its address outputs name.
#[derive(Clone, Copy)]
enum PortView {
    /// The port the service listens on inside its container: what another
    /// container, or a deployment target, reaches it on.
    Container,
    /// The port published on the host: what a native process reaches it on.
    Host {
        /// The port the daemon bound, when it was read back. `None` falls back
        /// to the declared one in the primary instance only: in a fork it is
        /// an error.
        published_port: Option<u16>,
    },
}

impl PortView {
    /// Port the address outputs of `resource_name` name.
    ///
    /// A host view falls back to the declared host port only in an instance
    /// that does not remap host ports: that port is the real one there. In a
    /// fork the declared port belongs to the primary instance, so a missing
    /// or zero read-back port is an error and never a fallback.
    fn pick(
        self,
        scope: &InstanceScope,
        resource_name: &str,
        container_port: u16,
        declared_host_port: u16,
    ) -> Result<u16> {
        match self {
            Self::Container => Ok(container_port),
            Self::Host { published_port } if scope.remaps_host_ports() => published_port
                .filter(|port| *port != 0)
                .ok_or_else(|| SpecError::NoPublishedPort {
                    resource: resource_name.to_owned(),
                }),
            Self::Host { published_port } => Ok(published_port.unwrap_or(declared_host_port)),
        }
    }
}

/// Shared resolution body behind both [`from_resource`] and
/// [`from_resource_on_host`].
///
/// `output_host` is the value surfaced in the `host` output (and folded into
/// any output derived from it, such as `url`). The container name (used for
/// [`ContainerSpec::name`], the actual runtime container) is always
/// `<project>_<resource_name>` regardless of `output_host`, which no longer
/// serves as a host name (the network alias does): only the
/// dependent-facing outputs change with the deployment target. `port_view`
/// only matters to managed resources: it picks which of their two ports the
/// address outputs name.
fn resolve(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
    output_host: &str,
    port_view: PortView,
) -> Result<ResolvedResource> {
    let name = scope.container_name(resource_name);
    match kind {
        ResourceKind::Postgres(c) => {
            spec_postgres(name, scope, resource_name, c, output_host, port_view)
        }
        ResourceKind::Redis(c) => spec_redis(name, scope, resource_name, c, output_host, port_view),
        ResourceKind::Container(c) => spec_container(name, scope, resource_name, c, output_host),
        ResourceKind::Dockerfile(c) => spec_dockerfile(name, scope, resource_name, c, output_host),
        ResourceKind::Process(c) => {
            refuse_declared_port_in_fork(scope, resource_name, c)?;
            Ok(spec_process(name, scope, resource_name, c))
        }
    }
}

/// Refuses to render the outputs of a process that declares a port, in an
/// instance that remaps host ports.
///
/// The declared port belongs to the primary instance: the port a fork process
/// listens on is reserved before its start and published by the runtime, never
/// derived from the declaration. The outputs built here can only name the
/// declared one, so a caller that reached them from a fork would hand every
/// consumer the address of the primary's process. The rendering a fork
/// consumer needs is [`crate::outputs_for_consumer_with_published`], and the
/// spec to start is [`lower_spec`].
fn refuse_declared_port_in_fork(
    scope: &InstanceScope,
    resource_name: &str,
    config: &ProcessConfig,
) -> Result<()> {
    if scope.remaps_host_ports() && config.port.is_some() {
        return Err(SpecError::NoPublishedPort {
            resource: resource_name.to_owned(),
        });
    }
    Ok(())
}

/// Lowers a `process` declaration to its [`ProcessSpec`] and the outputs a
/// container dependent sees.
///
/// `output_host` from [`resolve`] is deliberately not used. For every other
/// kind it is the hostname a dependent reaches the resource through, and the
/// export pipeline overrides it per deployment target. A process has no such
/// freedom: a container reaches it through the host gateway alias and nothing
/// else, and the export pipeline refuses a manifest holding a process rather
/// than rendering one, so no other value can ever be asked for here.
///
/// The outputs are empty when the process declares no port. That is not a
/// failure: a companion that listens on nothing starts normally, it simply
/// exposes no address. A reference to an address property of it is refused by
/// manifest validation, not here.
#[allow(clippy::needless_pass_by_value)]
fn spec_process(
    name: String,
    scope: &InstanceScope,
    resource_name: &str,
    c: &ProcessConfig,
) -> ResolvedResource {
    let spec = ProcessSpec {
        name,
        scope: scope.clone(),
        resource: resource_name.to_owned(),
        command: c.command.clone(),
        working_dir: c.working_dir.as_ref().map(PathBuf::from),
        env: c.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        // `ProcessConfig` carries no `secrets` map: `env` covers the need of
        // this lot, and the sensitive-value classification of #295 applies to
        // it without a new field.
        secret_env_keys: BTreeSet::new(),
        port: c.port.as_ref().map(ProcessPort::number),
        port_scheme: resolve_scheme(
            c.port.as_ref().and_then(|port| match port {
                ProcessPort::Detailed { scheme, .. } => Some(*scheme),
                ProcessPort::Number(_) => None,
            }),
            c.port.as_ref().map_or(0, ProcessPort::number),
            LinkPolicy::Web,
        ),
        pinned_port: None,
        avoided_ports: BTreeSet::new(),
    };

    let outputs = crate::consumer::process_outputs(
        HOST_GATEWAY_NAME,
        c.port.as_ref().map(ProcessPort::number),
    );

    ResolvedResource {
        spec: spec.into(),
        outputs,
    }
}

/// Display image label for a resource, derived without lowering the full
/// [`ContainerSpec`].
///
/// The runtime lowers a resource to its [`ContainerSpec`] only at start time,
/// after interpolation, because an interpolatable field such as a volume
/// mapping cannot be canonically parsed while it still holds a `${...}`
/// expression. This function lets the control plane show a resource's image
/// before it starts, mirroring the image selection [`from_resource`] performs
/// per kind. For a `container` it returns the (possibly still unresolved) image
/// reference verbatim; for a `dockerfile` it returns the locally built tag.
#[must_use]
pub fn image_label(scope: &InstanceScope, resource_name: &str, kind: &ResourceKind) -> String {
    match kind {
        ResourceKind::Container(c) => c.image.clone(),
        ResourceKind::Dockerfile(_) => scope.image_tag(resource_name),
        ResourceKind::Postgres(c) => c.image.clone().unwrap_or_else(|| {
            format!(
                "postgres:{}-alpine",
                c.version.as_deref().unwrap_or(DEFAULT_PG_VERSION)
            )
        }),
        ResourceKind::Redis(c) => c.image.clone().unwrap_or_else(|| {
            format!(
                "redis:{}-alpine",
                c.version.as_deref().unwrap_or(DEFAULT_REDIS_VERSION)
            )
        }),
        // A process has no image, so this label names the program instead:
        // `npm`, `cargo`, `python`. It is what actually runs, which is the
        // question the dashboard column answers for every other kind, even
        // though the field's name stops being literal here. An empty string
        // would be indistinguishable from a value missing by mistake, and the
        // word `process` only repeats the kind column.
        //
        // The first element always exists: `Manifest::validate` refuses an
        // empty `command`.
        ResourceKind::Process(c) => c.command.first().cloned().unwrap_or_default(),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn spec_postgres(
    name: String,
    scope: &InstanceScope,
    resource_name: &str,
    c: &PostgresConfig,
    output_host: &str,
    port_view: PortView,
) -> Result<ResolvedResource> {
    let version = c.version.as_deref().unwrap_or(DEFAULT_PG_VERSION);
    let image = c
        .image
        .clone()
        .unwrap_or_else(|| format!("postgres:{version}-alpine"));
    let database = c
        .database
        .clone()
        .unwrap_or_else(|| resource_name.to_owned());
    let user = c.user.clone().unwrap_or_else(|| DEFAULT_PG_USER.to_owned());
    let password = c.password.clone().unwrap_or_else(generate_random_password);
    let host_port = c.port.unwrap_or(POSTGRES_CONTAINER_PORT);
    let output_port = port_view.pick(scope, resource_name, POSTGRES_CONTAINER_PORT, host_port)?;

    let mut env = HashMap::new();
    env.insert("POSTGRES_DB".to_owned(), database);
    env.insert("POSTGRES_USER".to_owned(), user.clone());
    env.insert("POSTGRES_PASSWORD".to_owned(), password);

    let ports = vec![PortBinding {
        container_port: POSTGRES_CONTAINER_PORT,
        host_address: None,
        host_port: published_host_port(scope, host_port),
        scheme: resolve_scheme(None, POSTGRES_CONTAINER_PORT, LinkPolicy::NeverLinked),
    }];

    let volumes = volume_to_binding(
        scope,
        c.volume.as_ref(),
        "/var/lib/postgresql/data",
        &scope.managed_volume_name(resource_name),
    );

    let healthcheck = c
        .healthcheck
        .as_ref()
        .map(parse_healthcheck)
        .transpose()?
        .or_else(|| {
            Some(HealthcheckSpec {
                test: vec![
                    "CMD".to_owned(),
                    "pg_isready".to_owned(),
                    "-U".to_owned(),
                    user,
                ],
                interval: HEALTHCHECK_DEFAULT_INTERVAL,
                timeout: HEALTHCHECK_DEFAULT_TIMEOUT,
                retries: HEALTHCHECK_DEFAULT_RETRIES,
                start_period: HEALTHCHECK_DEFAULT_START_PERIOD,
            })
        });

    let spec = ContainerSpec {
        name,
        scope: scope.clone(),
        resource: resource_name.to_owned(),
        image: ImageSource::Pull(image),
        env: env.clone(),
        secret_env_keys: ["POSTGRES_PASSWORD".to_owned()].into_iter().collect(),
        ports,
        volumes,
        entrypoint: None,
        command: None,
        healthcheck,
        working_dir: None,
    };

    let mut outputs = ResourceOutputs::new();
    outputs.insert("host".to_owned(), output_host.to_owned());
    outputs.insert("port".to_owned(), output_port.to_string());
    let user_out = env.get("POSTGRES_USER").cloned().unwrap_or_default();
    let pwd_out = env.get("POSTGRES_PASSWORD").cloned().unwrap_or_default();
    let db_out = env.get("POSTGRES_DB").cloned().unwrap_or_default();
    outputs.insert("user".to_owned(), user_out.clone());
    outputs.insert("password".to_owned(), pwd_out.clone());
    outputs.insert("database".to_owned(), db_out.clone());
    // The structured outputs above stay raw, because they are handed to the
    // service as is. Only the URL is percent encoded, so a credential holding
    // a reserved character cannot move a boundary of the URL it sits in.
    outputs.insert(
        "url".to_owned(),
        format!(
            "postgres://{}:{}@{output_host}:{output_port}/{}",
            encode_userinfo(&user_out),
            encode_userinfo(&pwd_out),
            encode_path_segment(&db_out)
        ),
    );

    Ok(ResolvedResource {
        spec: spec.into(),
        outputs,
    })
}

#[allow(clippy::needless_pass_by_value)]
fn spec_redis(
    name: String,
    scope: &InstanceScope,
    resource_name: &str,
    c: &RedisConfig,
    output_host: &str,
    port_view: PortView,
) -> Result<ResolvedResource> {
    let version = c.version.as_deref().unwrap_or(DEFAULT_REDIS_VERSION);
    let image = c
        .image
        .clone()
        .unwrap_or_else(|| format!("redis:{version}-alpine"));
    let host_port = c.port.unwrap_or(REDIS_CONTAINER_PORT);
    let output_port = port_view.pick(scope, resource_name, REDIS_CONTAINER_PORT, host_port)?;

    let mut command = vec![Argument::literal("redis-server")];
    let mut env = HashMap::new();
    let mut secret_env_keys = BTreeSet::new();
    if let Some(password) = c.password.as_deref()
        && !password.is_empty()
    {
        env.insert("REDIS_PASSWORD".to_owned(), password.to_owned());
        secret_env_keys.insert("REDIS_PASSWORD".to_owned());
        env.insert("REDISCLI_AUTH".to_owned(), password.to_owned());
        secret_env_keys.insert("REDISCLI_AUTH".to_owned());
        command.push(Argument::literal("--requirepass"));
        command.push(Argument::secret("REDIS_PASSWORD"));
    }

    let ports = vec![PortBinding {
        container_port: REDIS_CONTAINER_PORT,
        host_address: None,
        host_port: published_host_port(scope, host_port),
        scheme: resolve_scheme(None, REDIS_CONTAINER_PORT, LinkPolicy::NeverLinked),
    }];

    let volumes = volume_to_binding(
        scope,
        c.volume.as_ref(),
        "/data",
        &scope.managed_volume_name(resource_name),
    );

    let healthcheck = c
        .healthcheck
        .as_ref()
        .map(parse_healthcheck)
        .transpose()?
        .or_else(|| {
            Some(HealthcheckSpec {
                test: vec![
                    "CMD-SHELL".to_owned(),
                    "redis-cli ping | grep -q PONG".to_owned(),
                ],
                interval: HEALTHCHECK_DEFAULT_INTERVAL,
                timeout: HEALTHCHECK_DEFAULT_TIMEOUT,
                retries: HEALTHCHECK_DEFAULT_RETRIES,
                start_period: HEALTHCHECK_DEFAULT_START_PERIOD,
            })
        });

    let password_out = c.password.clone().unwrap_or_default();
    let spec = ContainerSpec {
        name,
        scope: scope.clone(),
        resource: resource_name.to_owned(),
        image: ImageSource::Pull(image),
        env,
        secret_env_keys,
        ports,
        volumes,
        entrypoint: None,
        command: Some(command),
        healthcheck,
        working_dir: None,
    };

    let mut outputs = ResourceOutputs::new();
    outputs.insert("host".to_owned(), output_host.to_owned());
    outputs.insert("port".to_owned(), output_port.to_string());
    outputs.insert("password".to_owned(), password_out.clone());
    let url = if password_out.is_empty() {
        format!("redis://{output_host}:{output_port}")
    } else {
        format!(
            "redis://:{}@{output_host}:{output_port}",
            encode_userinfo(&password_out)
        )
    };
    outputs.insert("url".to_owned(), url);

    Ok(ResolvedResource {
        spec: spec.into(),
        outputs,
    })
}

#[allow(clippy::needless_pass_by_value)]
fn spec_container(
    name: String,
    scope: &InstanceScope,
    resource_name: &str,
    c: &ContainerConfig,
    output_host: &str,
) -> Result<ResolvedResource> {
    let mut env: HashMap<String, String> =
        c.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    env.extend(c.secrets.iter().map(|(k, v)| (k.clone(), v.clone())));
    let secret_env_keys = c.secrets.keys().cloned().collect();

    let ports = c
        .ports
        .iter()
        .map(|mapping| parse_port_mapping(mapping).map(|port| remap_port(scope, port)))
        .collect::<Result<Vec<_>>>()?;
    let volumes = c
        .volumes
        .iter()
        .map(|s| parse_volume_string(scope, s))
        .collect::<Result<Vec<_>>>()?;
    let entrypoint = c.entrypoint.as_ref().map(parse_command).map(as_literals);
    let command = c
        .command
        .as_ref()
        .map(parse_command)
        .filter(|cmd| !cmd.is_empty())
        .map(as_literals);
    let healthcheck = c.healthcheck.as_ref().map(parse_healthcheck).transpose()?;

    let ports_csv: String = ports
        .iter()
        .map(|p| p.container_port.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let spec = ContainerSpec {
        name,
        scope: scope.clone(),
        resource: resource_name.to_owned(),
        image: ImageSource::Pull(c.image.clone()),
        env,
        secret_env_keys,
        ports,
        volumes,
        entrypoint,
        command,
        healthcheck,
        working_dir: c.working_dir.clone(),
    };

    let mut outputs = ResourceOutputs::new();
    outputs.insert("host".to_owned(), output_host.to_owned());
    outputs.insert("ports".to_owned(), ports_csv);

    Ok(ResolvedResource {
        spec: spec.into(),
        outputs,
    })
}

#[allow(clippy::needless_pass_by_value)]
fn spec_dockerfile(
    name: String,
    scope: &InstanceScope,
    resource_name: &str,
    c: &DockerfileConfig,
    output_host: &str,
) -> Result<ResolvedResource> {
    let tag = scope.image_tag(resource_name);

    let mut env: HashMap<String, String> =
        c.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    env.extend(c.secrets.iter().map(|(k, v)| (k.clone(), v.clone())));
    let secret_env_keys = c.secrets.keys().cloned().collect();

    let build_args: HashMap<String, String> = c
        .build_args
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let ports = c
        .ports
        .iter()
        .map(|mapping| parse_port_mapping(mapping).map(|port| remap_port(scope, port)))
        .collect::<Result<Vec<_>>>()?;
    let volumes = c
        .volumes
        .iter()
        .map(|s| parse_volume_string(scope, s))
        .collect::<Result<Vec<_>>>()?;
    let entrypoint = c.entrypoint.as_ref().map(parse_command).map(as_literals);
    let command = c
        .command
        .as_ref()
        .map(parse_command)
        .filter(|cmd| !cmd.is_empty())
        .map(as_literals);
    let healthcheck = c.healthcheck.as_ref().map(parse_healthcheck).transpose()?;

    let ports_csv: String = ports
        .iter()
        .map(|p| p.container_port.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let spec = ContainerSpec {
        name,
        scope: scope.clone(),
        resource: resource_name.to_owned(),
        image: ImageSource::Build {
            context: c.context.clone(),
            dockerfile: c.dockerfile.clone(),
            build_args,
            target: c.target.clone(),
            tag,
        },
        env,
        secret_env_keys,
        ports,
        volumes,
        entrypoint,
        command,
        healthcheck,
        working_dir: c.working_dir.clone(),
    };

    let mut outputs = ResourceOutputs::new();
    outputs.insert("host".to_owned(), output_host.to_owned());
    outputs.insert("ports".to_owned(), ports_csv);

    Ok(ResolvedResource {
        spec: spec.into(),
        outputs,
    })
}

/// Host port a declared binding publishes in `scope`: the declared one for
/// the primary instance, `0` (a free port chosen by the daemon) for a fork.
fn published_host_port(scope: &InstanceScope, declared: u16) -> u16 {
    if scope.remaps_host_ports() {
        0
    } else {
        declared
    }
}

/// Applies the host port policy of `scope` to a parsed binding.
fn remap_port(scope: &InstanceScope, mut binding: PortBinding) -> PortBinding {
    binding.host_port = published_host_port(scope, binding.host_port);
    binding
}

fn volume_to_binding(
    scope: &InstanceScope,
    volume: Option<&Volume>,
    target: &str,
    managed_name: &str,
) -> Vec<VolumeBinding> {
    match volume {
        None | Some(Volume::Boolean(true)) => vec![VolumeBinding {
            source: VolumeSource::Named(managed_name.to_owned()),
            target: target.to_owned(),
        }],
        Some(Volume::Boolean(false)) => Vec::new(),
        Some(Volume::Named(name)) => vec![VolumeBinding {
            source: VolumeSource::Named(scope.named_volume_name(name)),
            target: target.to_owned(),
        }],
    }
}

fn parse_port_mapping(mapping: &PortMapping) -> Result<PortBinding> {
    match mapping {
        PortMapping::Container(port) => Ok(container_binding(*port, None)),
        PortMapping::Mapping(s) => parse_port_string(s, None),
        PortMapping::Detailed(detailed) => match &detailed.mapping {
            PortTarget::Container(port) => Ok(container_binding(*port, Some(detailed.scheme))),
            PortTarget::Mapping(s) => parse_port_string(s, Some(detailed.scheme)),
        },
        _ => Err(SpecError::InvalidSpec(
            "invalid port mapping: unsupported form".to_owned(),
        )),
    }
}

fn container_binding(port: u16, declared: Option<PortScheme>) -> PortBinding {
    PortBinding {
        container_port: port,
        host_address: None,
        host_port: port,
        scheme: resolve_scheme(declared, port, LinkPolicy::Web),
    }
}

/// Splits `host_port:container_port` out of the text following a host address.
fn parse_port_pair(host_port: &str, container_port: &str) -> Result<(u16, u16)> {
    let host_port: u16 = host_port
        .parse()
        .map_err(|_| SpecError::InvalidSpec(format!("invalid host port `{host_port}`")))?;
    let container_port: u16 = container_port.parse().map_err(|_| {
        SpecError::InvalidSpec(format!("invalid container port `{container_port}`"))
    })?;
    Ok((host_port, container_port))
}

/// Validates the host interface of a port mapping.
///
/// The address ends up in a link, so it must be an IP address: the container
/// daemon refuses anything else anyway, and refusing it here gives the
/// diagnostic before a start rather than after.
fn parse_host_address(input: &str) -> Result<String> {
    input
        .parse::<IpAddr>()
        .map(|_| input.to_owned())
        .map_err(|_| SpecError::InvalidSpec(format!("invalid host address `{input}`")))
}

fn parse_port_string(input: &str, declared: Option<PortScheme>) -> Result<PortBinding> {
    let invalid = || SpecError::InvalidSpec(format!("invalid port mapping `{input}`"));

    let (host_address, ports) = if let Some(rest) = input.strip_prefix('[') {
        let (address, after) = rest.split_once(']').ok_or_else(invalid)?;
        let ports = after.strip_prefix(':').ok_or_else(invalid)?;
        let address = address
            .parse::<Ipv6Addr>()
            .map_err(|_| SpecError::InvalidSpec(format!("invalid host address `{address}`")))?;
        (Some(address.to_string()), ports)
    } else {
        let segments: Vec<&str> = input.split(':').collect();
        match segments.as_slice() {
            [_, _] => (None, input),
            [address, _, _] => {
                let address = parse_host_address(address)?;
                let ports = input
                    .split_once(':')
                    .map(|(_, ports)| ports)
                    .ok_or_else(invalid)?;
                (Some(address), ports)
            }
            _ => return Err(invalid()),
        }
    };

    let (host_port, container_port) = ports.split_once(':').ok_or_else(invalid)?;
    let (host_port, container_port) = parse_port_pair(host_port, container_port)?;
    Ok(PortBinding {
        container_port,
        host_address,
        host_port,
        scheme: resolve_scheme(declared, container_port, LinkPolicy::Web),
    })
}

fn parse_volume_string(scope: &InstanceScope, input: &str) -> Result<VolumeBinding> {
    let mapping =
        VolumeMapping::parse(input).map_err(|source| SpecError::InvalidSpec(source.to_string()))?;
    let source = match mapping.source() {
        MappingSource::HostPath(path) => VolumeSource::HostPath(path.clone()),
        MappingSource::Named(name) => VolumeSource::Named(scope.named_volume_name(name)),
    };
    Ok(VolumeBinding {
        source,
        target: mapping.target().to_owned(),
    })
}

fn parse_command(command: &Command) -> Vec<String> {
    match command {
        Command::Single(s) => vec!["sh".to_owned(), "-c".to_owned(), s.clone()],
        Command::Args(args) => args.clone(),
    }
}

/// Wraps every element of a hand-written command as an [`Argument::Literal`].
///
/// A resource resolved directly from a manifest declaration (`container`,
/// `dockerfile`) never carries a credential in its `entrypoint` or `command`:
/// only a generated command such as redis's `--requirepass` references an
/// environment key through [`Argument::Secret`].
fn as_literals(arguments: Vec<String>) -> Vec<Argument> {
    arguments.into_iter().map(Argument::literal).collect()
}

fn parse_healthcheck(hc: &Healthcheck) -> Result<HealthcheckSpec> {
    Ok(HealthcheckSpec {
        test: hc.test.clone(),
        interval: parse_duration(&hc.interval)?,
        timeout: parse_duration(&hc.timeout)?,
        retries: hc.retries,
        start_period: parse_duration(&hc.start_period)?,
    })
}

/// Parses a manifest duration through the single grammar of the project.
///
/// Lowering used to re-implement this with `f64`, which silently saturated on
/// an oversized value and lost precision on a fractional one, and which read
/// strings differently from the validation pass.
fn parse_duration(input: &str) -> Result<Duration> {
    lightshuttle_manifest::canonical::parse_duration(input)
        .map_err(|source| SpecError::InvalidSpec(source.to_string()))
}

/// Generate a 24-character alphanumeric password from a cryptographically
/// secure random source.
///
/// The alphabet excludes visually ambiguous characters (`0`, `O`, `1`,
/// `I`, `l`). The password is for local development and is surfaced
/// through `lightshuttle ps`; production export still requires an
/// explicit password.
pub(crate) fn generate_random_password() -> String {
    use rand::RngExt;

    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    const LEN: usize = 24;

    let mut rng = rand::rng();
    (0..LEN)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Argument, InstanceScope, VolumeSource, from_resource, generate_random_password,
        parse_command, parse_duration, parse_port_string, parse_volume_string,
    };
    use crate::error::SpecError;
    use lightshuttle_manifest::{Command, ResourceKind};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn parse_port_string_two_part() {
        let b = parse_port_string("8080:80", None).unwrap();
        assert_eq!(b.host_port, 8080);
        assert_eq!(b.container_port, 80);
        assert_eq!(b.host_address, None);
    }

    #[test]
    fn parse_port_string_three_part() {
        let b = parse_port_string("127.0.0.1:8080:80", None).unwrap();
        assert_eq!(b.host_port, 8080);
        assert_eq!(b.container_port, 80);
        assert_eq!(b.host_address.as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn parse_port_string_single_part_is_error() {
        assert!(parse_port_string("80", None).is_err());
    }

    #[test]
    fn parse_port_string_non_numeric_is_error() {
        assert!(parse_port_string("abc:80", None).is_err());
    }

    #[test]
    fn parse_volume_string_named() {
        let b = parse_volume_string(&InstanceScope::primary("p"), "data:/var/lib/data").unwrap();
        assert!(matches!(b.source, VolumeSource::Named(_)));
        assert_eq!(b.target, "/var/lib/data");
    }

    #[test]
    fn parse_volume_string_relative_host() {
        let b = parse_volume_string(&InstanceScope::primary("p"), "./src:/app").unwrap();
        assert!(matches!(b.source, VolumeSource::HostPath(_)));
        assert_eq!(b.target, "/app");
    }

    #[test]
    fn parse_volume_string_absolute_host() {
        let b = parse_volume_string(&InstanceScope::primary("p"), "/abs/path:/app").unwrap();
        assert!(matches!(b.source, VolumeSource::HostPath(_)));
        assert_eq!(b.target, "/app");
    }

    #[test]
    fn parse_volume_string_no_colon_is_error() {
        assert!(parse_volume_string(&InstanceScope::primary("p"), "nodatahere").is_err());
    }

    #[test]
    fn parse_volume_string_braces_in_name_is_error() {
        assert!(parse_volume_string(&InstanceScope::primary("p"), "my{vol}:/data").is_err());
    }

    #[test]
    fn parse_duration_seconds() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
    }

    #[test]
    fn parse_duration_milliseconds() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
    }

    #[test]
    fn parse_duration_minutes() {
        assert_eq!(parse_duration("1m").unwrap(), Duration::from_secs(60));
    }

    #[test]
    fn parse_duration_unknown_unit_is_error() {
        assert!(parse_duration("10x").is_err());
    }

    #[test]
    fn parse_duration_no_unit_is_error() {
        assert!(parse_duration("10").is_err());
    }

    #[test]
    fn parse_duration_no_digits_is_error() {
        assert!(parse_duration("s").is_err());
    }

    #[test]
    fn parse_command_empty_args_produces_empty_vec() {
        assert!(parse_command(&Command::Args(vec![])).is_empty());
    }

    #[test]
    fn parse_command_single_becomes_sh_c() {
        let v = parse_command(&Command::Single("echo hi".to_owned()));
        assert_eq!(v, vec!["sh", "-c", "echo hi"]);
    }

    #[test]
    fn generated_password_has_expected_shape() {
        let password = generate_random_password();
        assert_eq!(password.len(), 24);
        assert!(
            password
                .chars()
                .all(|c| c.is_ascii_alphanumeric() && !"0O1Il".contains(c)),
            "password must be unambiguous alphanumeric, got `{password}`"
        );
    }

    #[test]
    fn generated_passwords_are_distinct() {
        // A clock-seeded generator would collide for calls within the
        // same instant; a CSPRNG must not.
        let first = generate_random_password();
        let second = generate_random_password();
        assert_ne!(first, second);
    }

    #[test]
    fn entrypoint_resolves_to_argv_and_leaves_command_alone() {
        let yaml = r#"
project:
  name: app
resources:
  svc:
    dockerfile:
      context: .
      entrypoint: ["sh", "-c"]
      command: ["echo hi"]
"#;
        let manifest = lightshuttle_manifest::Manifest::parse(yaml).expect("manifest parses");
        let resolved = from_resource(
            &InstanceScope::primary("app"),
            "svc",
            &manifest.resources["svc"],
        )
        .expect("resolution succeeds");
        assert_eq!(
            resolved
                .spec
                .as_container()
                .expect("resolved to a container")
                .entrypoint,
            Some(vec![Argument::literal("sh"), Argument::literal("-c")])
        );
        assert_eq!(
            resolved
                .spec
                .as_container()
                .expect("resolved to a container")
                .command,
            Some(vec![Argument::literal("echo hi")]),
            "resolving an entrypoint must not disturb the command"
        );
    }

    #[test]
    fn entrypoint_without_command_leaves_command_none() {
        let yaml = r#"
project:
  name: app
resources:
  svc:
    dockerfile:
      context: .
      entrypoint: ["sh", "-c", "entrypoint.sh"]
"#;
        let manifest = lightshuttle_manifest::Manifest::parse(yaml).expect("manifest parses");
        let resolved = from_resource(
            &InstanceScope::primary("app"),
            "svc",
            &manifest.resources["svc"],
        )
        .expect("resolution succeeds");
        assert_eq!(
            resolved
                .spec
                .as_container()
                .expect("resolved to a container")
                .entrypoint,
            Some(vec![
                Argument::literal("sh"),
                Argument::literal("-c"),
                Argument::literal("entrypoint.sh")
            ])
        );
        assert_eq!(
            resolved
                .spec
                .as_container()
                .expect("resolved to a container")
                .command,
            None,
            "entrypoint alone must not synthesise a command: the image CMD, not the manifest, decides what runs"
        );
    }

    #[test]
    fn absent_entrypoint_resolves_to_none() {
        let yaml = r"
project:
  name: app
resources:
  svc:
    dockerfile:
      context: .
";
        let manifest = lightshuttle_manifest::Manifest::parse(yaml).expect("manifest parses");
        let resolved = from_resource(
            &InstanceScope::primary("app"),
            "svc",
            &manifest.resources["svc"],
        )
        .expect("resolution succeeds");
        assert_eq!(
            resolved
                .spec
                .as_container()
                .expect("resolved to a container")
                .entrypoint,
            None,
            "existing manifests must be unaffected"
        );
    }

    #[test]
    fn generated_resources_declare_no_entrypoint() {
        let yaml = r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
  db:
    postgres:
      version: '16'
";
        let manifest = lightshuttle_manifest::Manifest::parse(yaml).expect("manifest parses");
        for name in ["cache", "db"] {
            let resolved = from_resource(
                &InstanceScope::primary("app"),
                name,
                &manifest.resources[name],
            )
            .expect("resolution succeeds");
            assert_eq!(
                resolved
                    .spec
                    .as_container()
                    .expect("resolved to a container")
                    .entrypoint,
                None,
                "{name} must keep the image entrypoint"
            );
        }
        let cache = from_resource(
            &InstanceScope::primary("app"),
            "cache",
            &manifest.resources["cache"],
        )
        .expect("resolution succeeds");
        assert_eq!(
            cache
                .spec
                .as_container()
                .expect("resolved to a container")
                .command,
            Some(vec![Argument::literal("redis-server")]),
            "the redis command must be untouched"
        );
    }

    fn fork_scope() -> InstanceScope {
        let key = crate::instance::InstanceKey::parse("k").unwrap();
        InstanceScope::keyed("app", key, PathBuf::from("/w"))
    }

    fn postgres_kind() -> ResourceKind {
        ResourceKind::Postgres(lightshuttle_manifest::PostgresConfig::default())
    }

    #[test]
    fn a_fork_never_falls_back_to_the_declared_host_port() {
        let error = super::from_resource_for_native_process(
            &fork_scope(),
            "db",
            &postgres_kind(),
            "127.0.0.1",
            None,
        )
        .expect_err("a fork without a read-back port must fail closed");

        assert!(matches!(error, SpecError::NoPublishedPort { .. }));
    }

    #[test]
    fn a_fork_never_renders_a_zero_host_port() {
        let error = super::from_resource_for_native_process(
            &fork_scope(),
            "db",
            &postgres_kind(),
            "127.0.0.1",
            Some(0),
        )
        .expect_err("zero names nothing");

        assert!(matches!(error, SpecError::NoPublishedPort { .. }));
    }

    #[test]
    fn a_fork_renders_the_port_read_back() {
        let resolved = super::from_resource_for_native_process(
            &fork_scope(),
            "db",
            &postgres_kind(),
            "127.0.0.1",
            Some(49153),
        )
        .unwrap();

        assert_eq!(resolved.outputs["port"], "49153");
    }

    #[test]
    fn the_primary_keeps_the_declared_host_port_without_a_read_back() {
        let resolved = super::from_resource_for_native_process(
            &InstanceScope::primary("app"),
            "db",
            &postgres_kind(),
            "127.0.0.1",
            None,
        )
        .unwrap();

        assert_eq!(resolved.outputs["port"], "5432");
    }
}

/// One element of a container's `command` or `entrypoint` list, carrying
/// enough information for an export target to decide whether the element
/// is safe to copy verbatim or must instead be redacted behind a
/// reference to a declared environment key.
///
/// A resolver that builds a [`ContainerSpec`] from a manifest resource
/// chooses one variant per argument: [`Argument::Literal`] for a value
/// that carries no secret, and [`Argument::Secret`] for a value that must
/// be looked up from the environment shared with the container instead of
/// being written into the argument itself. This is what lets an export
/// target keep a credential out of a command line without dropping the
/// argument that carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Argument {
    /// A value copied verbatim into the exported command line.
    Literal(String),
    /// A reference to an environment key. The key name is carried here,
    /// never the value it resolves to.
    Secret(String),
}

impl Argument {
    /// Builds an [`Argument::Literal`] carrying `value` as-is.
    #[must_use]
    pub fn literal(value: impl Into<String>) -> Self {
        Self::Literal(value.into())
    }

    /// Builds an [`Argument::Secret`] referencing the environment key
    /// `environment_key`.
    #[must_use]
    pub fn secret(environment_key: impl Into<String>) -> Self {
        Self::Secret(environment_key.into())
    }

    /// Resolves this argument against `env`.
    ///
    /// A [`Argument::Literal`] resolves to its own value regardless of
    /// `env`. A [`Argument::Secret`] resolves to the value stored under
    /// its environment key in `env`, or to `None` when that key is
    /// absent, so a caller can treat a missing secret as an error instead
    /// of silently emitting an empty string.
    #[must_use]
    pub fn resolve<'a>(&'a self, env: &'a HashMap<String, String>) -> Option<&'a str> {
        match self {
            Self::Literal(value) => Some(value.as_str()),
            Self::Secret(key) => env.get(key).map(String::as_str),
        }
    }
}
