//! Docker container runtime backed by the `bollard` crate.
//!
//! Exposes [`DockerRuntime`], the first concrete implementation of
//! [`crate::ResourceRuntime`]. All Docker I/O is async and goes through a
//! single `bollard::Docker` client stored in the struct.
//!
//! ## Network model
//!
//! Each project gets a dedicated user-defined bridge network named
//! `lightshuttle-<project>`, where the project name goes through the canonical
//! DNS normalisation. That normalisation is injective, so two distinct project
//! names never land on one network. An existing network is reused only when it
//! carries this project's [`LABEL_PROJECT`]; a same-named network owned by
//! anything else is refused rather than shared. Containers are attached with
//! their resource name as a DNS alias, so `${resources.db.host}` resolves to
//! `db` inside the network. [`DockerRuntime::connect`] uses the platform
//! default transport (Unix socket on Linux and macOS, named pipe on Windows).
//!
//! ## Container naming
//!
//! Each container is named `<project>_<resource>` as defined by
//! [`lightshuttle_spec::ContainerSpec`]. The lifecycle manager removes any
//! previous container with the same name before every `start` so that a re-up
//! never collides with a stale entry.
//!
//! ## Port binding
//!
//! Published ports bind to `127.0.0.1` by default (see the private
//! `DEFAULT_HOST_BIND_ADDRESS` constant), so managed services are never
//! exposed to the wider network on a developer workstation. A manifest can
//! request a broader bind via the `address:host:container` port notation.
//!
//! ## Labels
//!
//! Every container receives two labels: [`LABEL_PROJECT`] and
//! [`LABEL_RESOURCE`]. These let the CLI implement `ps` and `down` without
//! relying on in-memory state.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::models::{
    ContainerCreateBody, ContainerSummaryStateEnum, EndpointSettings, HealthConfig, HostConfig,
    NetworkCreateRequest, NetworkingConfig, PortBinding as BollardPortBinding,
};
use bollard::query_parameters::{
    BuildImageOptionsBuilder, BuilderVersion, CreateContainerOptionsBuilder,
    CreateImageOptionsBuilder, ListContainersOptionsBuilder, LogsOptionsBuilder,
    RemoveContainerOptionsBuilder, StartContainerOptions, StopContainerOptionsBuilder,
};
use bytes::Bytes;
use futures::stream::{Stream, StreamExt};

use lightshuttle_manifest::{DnsName, ImageReference};

use crate::error::{Result, RuntimeError};
use crate::project_sweep::ProjectInventory;
use crate::runtime::{
    ContainerStatus, LogChunk, LogChunkStream, LogStream, ResourceId, ResourceRuntime,
};
use lightshuttle_spec::{
    Argument, HealthcheckSpec, ImageSource, PortBinding, ResourceSpec, VolumeBinding, VolumeSource,
};

const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Tag assumed when a reference carries none, matching the daemon default.
const DEFAULT_TAG: &str = "latest";

/// Prefix every LightShuttle managed Docker network carries.
const NETWORK_PREFIX: &str = "lightshuttle-";

/// Docker container runtime backed by the `bollard` crate.
///
/// Connects to the local Docker daemon using the platform default transport
/// (Unix socket on Linux and macOS, named pipe on Windows). Implements
/// [`crate::ResourceRuntime`] so it can be passed to [`crate::LifecycleManager`].
///
/// # Example
///
/// ```rust,no_run
/// use lightshuttle_runtime::DockerRuntime;
///
/// # fn example() -> lightshuttle_runtime::Result<()> {
/// let runtime = DockerRuntime::connect()?;
/// # Ok(())
/// # }
/// ```
pub struct DockerRuntime {
    client: Docker,
}

impl DockerRuntime {
    /// Connect to the local Docker daemon using the platform default transport.
    ///
    /// Returns [`crate::RuntimeError::Connect`] when the daemon socket or named
    /// pipe cannot be reached.
    pub fn connect() -> Result<Self> {
        let client = Docker::connect_with_local_defaults().map_err(RuntimeError::Connect)?;
        Ok(Self { client })
    }

    /// Wrap an existing `bollard::Docker` client.
    ///
    /// Useful when the caller manages the client lifetime directly or needs a
    /// custom transport (e.g. a TLS-secured remote daemon or a test double).
    #[must_use]
    pub fn from_client(client: Docker) -> Self {
        Self { client }
    }

    /// Makes `image` available locally: inspects the local store first and
    /// pulls only when the daemon reports the image as missing.
    async fn ensure_image(&self, image: &str) -> Result<()> {
        let (from_image, tag) = split_image_ref(image)?;
        let options = CreateImageOptionsBuilder::default()
            .from_image(&from_image)
            .tag(&tag)
            .build();
        let mut stream = self.client.create_image(Some(options), None, None);
        while let Some(event) = stream.next().await {
            event.map_err(|e| RuntimeError::ImagePull {
                image: image.to_owned(),
                source: e,
            })?;
        }
        Ok(())
    }

    /// List every container labelled with `lightshuttle.project=<project>`.
    ///
    /// Includes stopped and dead containers, so the CLI can implement `ps`
    /// and `down` without relying on in-memory state. The result is sorted
    /// alphabetically by resource name.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use lightshuttle_runtime::DockerRuntime;
    ///
    /// # async fn example() -> lightshuttle_runtime::Result<()> {
    /// let runtime = DockerRuntime::connect()?;
    /// let containers = runtime.list_managed("myapp").await?;
    /// for c in &containers {
    ///     println!("{}: {:?}", c.resource, c.status);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_managed(&self, project: &str) -> Result<Vec<ManagedContainer>> {
        let label_filter = format!("{LABEL_PROJECT}={project}");
        let mut filters: HashMap<String, Vec<String>> = HashMap::new();
        filters.insert("label".to_owned(), vec![label_filter]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        let summaries = self
            .client
            .list_containers(Some(options))
            .await
            .map_err(|source| RuntimeError::Inspect {
                id: format!("project={project}"),
                source,
            })?;

        let mut out = Vec::with_capacity(summaries.len());
        for summary in summaries {
            let Some(id) = summary.id else { continue };
            let resource = summary
                .labels
                .as_ref()
                .and_then(|labels| labels.get(LABEL_RESOURCE))
                .cloned()
                .unwrap_or_else(|| "<unknown>".to_owned());
            let status = parse_summary_state(summary.state.as_ref());
            out.push(ManagedContainer {
                id: ResourceId::new(id),
                resource,
                status,
            });
        }
        out.sort_by(|a, b| a.resource.cmp(&b.resource));
        Ok(out)
    }

    async fn build_image(
        &self,
        context: &str,
        dockerfile: &str,
        build_args: &HashMap<String, String>,
        target: Option<&str>,
        tag: &str,
    ) -> Result<()> {
        // A process-unique id keeps concurrent BuildKit builds from
        // colliding on the same gRPC session.
        static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

        let context_owned = context.to_owned();
        let tar_bytes =
            tokio::task::spawn_blocking(move || build_tar_archive(Path::new(&context_owned)))
                .await
                .map_err(|join_err| {
                    RuntimeError::InvalidSpec(format!("tar build task panicked: {join_err}"))
                })?
                .map_err(|io_err| {
                    RuntimeError::InvalidSpec(format!("failed to build tar archive: {io_err}"))
                })?;

        let session_id = format!(
            "lightshuttle-build-{}",
            SESSION_COUNTER.fetch_add(1, Ordering::Relaxed)
        );

        let options = BuildImageOptionsBuilder::default()
            .dockerfile(dockerfile)
            .t(tag)
            .rm(true)
            .buildargs(build_args)
            .target(target.unwrap_or(""))
            .version(BuilderVersion::BuilderBuildKit)
            .session(&session_id)
            .build();

        let mut stream = self.client.build_image(
            options,
            None,
            Some(bollard::body_full(Bytes::from(tar_bytes))),
        );
        while let Some(event) = stream.next().await {
            let info = event.map_err(RuntimeError::Build)?;
            if let Some(detail) = info.error_detail {
                let message = detail
                    .message
                    .unwrap_or_else(|| "unknown build error".to_owned());
                return Err(RuntimeError::BuildFailed(message));
            }
        }
        Ok(())
    }
}

/// Build a tar archive from `context`, respecting `.dockerignore`
/// patterns found within. Returns the raw tar bytes (uncompressed).
///
/// Symbolic links are archived as links with their target unchanged, never
/// followed, exactly as `docker build` sends them. A target outside the
/// context, absolute or missing is kept as written: the daemon resolves links
/// within the context root, so it cannot reach host files through one.
fn build_tar_archive(context: &Path) -> std::io::Result<Vec<u8>> {
    use ignore::WalkBuilder;

    let mut buf: Vec<u8> = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut buf);
        builder.follow_symlinks(false);

        let walker = WalkBuilder::new(context)
            .add_custom_ignore_filename(".dockerignore")
            .git_ignore(false)
            .git_exclude(false)
            .git_global(false)
            .hidden(false)
            .build();

        for entry in walker {
            let entry = entry.map_err(|e| std::io::Error::other(format!("walk error: {e}")))?;
            let path = entry.path();
            let relative = match path.strip_prefix(context) {
                Ok(p) if !p.as_os_str().is_empty() => p,
                _ => continue,
            };
            let Some(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                builder.append_dir(relative, path)?;
            } else if file_type.is_file() {
                let mut file = std::fs::File::open(path)?;
                builder.append_file(relative, &mut file)?;
            } else if file_type.is_symlink() {
                builder.append_path_with_name(path, relative)?;
            }
        }
        builder.finish()?;
    }
    Ok(buf)
}

/// Build the Docker network name for a project.
///
/// Derived through the canonical DNS normalisation, which is injective:
/// `foo_bar` and `foo-bar` used to map onto the same name, so two separately
/// named projects attached their containers to one network and could reach
/// each other.
///
/// # Errors
///
/// Returns [`RuntimeError::InvalidSpec`] when the project name is empty.
fn network_name(project: &str) -> Result<String> {
    let label = DnsName::from_manifest_name(project)
        .map_err(|source| RuntimeError::InvalidSpec(source.to_string()))?;
    Ok(format!("{NETWORK_PREFIX}{}", label.as_str()))
}

/// Rejects a network that carries this name but belongs to something else.
///
/// A name being free of collisions between projects does not make it free of
/// collisions with the rest of the host: a network created by hand, or by an
/// older version, can carry the same name. Attaching to it would silently
/// place the project on a network nobody owns.
fn ensure_network_ownership(
    name: &str,
    project: &str,
    labels: Option<&HashMap<String, String>>,
) -> Result<()> {
    let owner = labels.and_then(|labels| labels.get(LABEL_PROJECT));
    if owner.is_some_and(|owner| owner == project) {
        return Ok(());
    }
    Err(RuntimeError::InvalidSpec(match owner {
        Some(owner) => format!(
            "network `{name}` already exists and belongs to project `{owner}`, not `{project}`. Remove it, or rename one of the two projects."
        ),
        None => format!(
            "network `{name}` already exists and was not created by LightShuttle. Remove it, or rename the project, rather than sharing a network of unknown ownership."
        ),
    }))
}

impl ProjectInventory for DockerRuntime {
    async fn list_managed(&self, project: &str) -> Result<Vec<ManagedContainer>> {
        Self::list_managed(self, project).await
    }
}

impl ResourceRuntime for DockerRuntime {
    async fn ensure_project_network(&self, project: &str) -> Result<()> {
        let name = network_name(project)?;

        match self.client.inspect_network(&name, None).await {
            Ok(existing) => {
                return ensure_network_ownership(&name, project, existing.labels.as_ref());
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {}
            Err(e) => return Err(RuntimeError::NetworkCreate { name, source: e }),
        }

        let mut labels = HashMap::new();
        labels.insert(LABEL_PROJECT.to_owned(), project.to_owned());
        let config = NetworkCreateRequest {
            name: name.clone(),
            driver: Some("bridge".to_owned()),
            labels: Some(labels),
            ..Default::default()
        };
        match self.client.create_network(config).await {
            // 409 = another concurrent start already created the network.
            Ok(_)
            | Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 409, ..
            }) => Ok(()),
            Err(e) => Err(RuntimeError::NetworkCreate { name, source: e }),
        }
    }

    async fn teardown_project_network(&self, project: &str) -> Result<()> {
        let name = network_name(project)?;

        // Never remove a network this project does not own. A name collision
        // with something else on the host must not turn a teardown into
        // collateral damage.
        match self.client.inspect_network(&name, None).await {
            Ok(existing) => ensure_network_ownership(&name, project, existing.labels.as_ref())?,
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => return Ok(()),
            Err(e) => return Err(RuntimeError::NetworkRemove { name, source: e }),
        }

        match self.client.remove_network(&name).await {
            Ok(())
            | Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(()),
            Err(e) => Err(RuntimeError::NetworkRemove { name, source: e }),
        }
    }

    async fn process_bind_address(&self, project: &str) -> Result<IpAddr> {
        let name = network_name(project)?;

        // No project network means the project holds no container, so nothing
        // is asking to reach the process. The loopback is then the most closed
        // address that meets the need, which is the same reasoning that refused
        // `0.0.0.0` outright.
        let gateway = match self.client.inspect_network(&name, None).await {
            Ok(existing) => project_network_gateway(&existing),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => return Ok(LOOPBACK),
            Err(source) => return Err(RuntimeError::NetworkCreate { name, source }),
        };

        // Measured on 2026-09-26: a Docker Desktop daemon reports
        // `Docker Desktop` here, on Windows as on macOS. `OSType` does not
        // discriminate, because Desktop runs a Linux virtual machine and
        // reports `linux` too.
        //
        // Desktop proxies the host loopback into every container by itself, and
        // its project gateway is not an address the host can bind to, so
        // loopback is both sufficient and the only thing that works. A daemon
        // that does not identify itself as Desktop is treated as a bare Linux
        // engine: binding the gateway there is required for a container to
        // reach the process, and if that guess is wrong the bind fails loudly
        // instead of leaving the process quietly unreachable.
        let info = self.client.info().await.map_err(RuntimeError::Connect)?;
        let is_docker_desktop = info
            .operating_system
            .as_deref()
            .is_some_and(|system| system.contains("Docker Desktop"));

        if is_docker_desktop {
            return Ok(LOOPBACK);
        }
        gateway.ok_or_else(|| {
            RuntimeError::InvalidSpec(format!(
                "the project network `{name}` reports no gateway address, so a native process has nothing to bind to that a container could reach"
            ))
        })
    }

    async fn start(&self, spec: &ResourceSpec) -> Result<ResourceId> {
        let ResourceSpec::Container(spec) = spec else {
            // Reaching this arm means something routed a `process` to the
            // container daemon. That is a routing defect in the caller, not a
            // manifest the user can fix, so it is reported as an invalid spec
            // rather than dressed up as a daemon failure. `HostRuntime` is the
            // type that routes, and it never sends a process here.
            return Err(RuntimeError::InvalidSpec(
                "a `process` resource is supervised by the host, not started by the container daemon"
                    .to_owned(),
            ));
        };
        let image_ref = match &spec.image {
            ImageSource::Pull(image) => {
                self.ensure_image(image).await?;
                image.clone()
            }
            ImageSource::Build {
                context,
                dockerfile,
                build_args,
                target,
                tag,
            } => {
                self.build_image(context, dockerfile, build_args, target.as_deref(), tag)
                    .await?;
                tag.clone()
            }
        };

        self.ensure_project_network(&spec.project).await?;

        let net = network_name(&spec.project)?;
        let mut endpoints = HashMap::new();
        endpoints.insert(
            net,
            EndpointSettings {
                aliases: Some(vec![spec.resource.clone()]),
                ..Default::default()
            },
        );
        let networking_config = NetworkingConfig {
            endpoints_config: Some(endpoints),
        };

        let host_config = build_host_config(&spec.ports, &spec.volumes);
        let exposed_ports = build_exposed_ports(&spec.ports);
        let env = build_env(&spec.env);
        let healthcheck = spec.healthcheck.as_ref().map(build_healthcheck);
        let labels = build_labels(&spec.project, &spec.resource);
        let entrypoint = spec
            .entrypoint
            .as_deref()
            .map(|arguments| resolve_arguments(arguments, &spec.env))
            .transpose()?;
        let cmd = spec
            .command
            .as_deref()
            .map(|arguments| resolve_arguments(arguments, &spec.env))
            .transpose()?;

        let config = ContainerCreateBody {
            image: Some(image_ref),
            env: Some(env),
            entrypoint,
            cmd,
            working_dir: spec.working_dir.clone(),
            host_config: Some(host_config),
            exposed_ports: Some(exposed_ports),
            healthcheck,
            labels: Some(labels),
            networking_config: Some(networking_config),
            ..Default::default()
        };

        let create_options = CreateContainerOptionsBuilder::default()
            .name(&spec.name)
            .build();

        let created = self
            .client
            .create_container(Some(create_options), config)
            .await
            .map_err(RuntimeError::Start)?;

        self.client
            .start_container(&created.id, None::<StartContainerOptions>)
            .await
            .map_err(RuntimeError::Start)?;

        Ok(ResourceId::new(created.id))
    }

    async fn stop(&self, id: &ResourceId, grace: Duration) -> Result<()> {
        #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
        let options = StopContainerOptionsBuilder::default()
            .t(grace.as_secs() as i32)
            .build();
        match self.client.stop_container(id.as_str(), Some(options)).await {
            Ok(_)
            | Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 304 | 404,
                ..
            }) => Ok(()),
            Err(e) => Err(RuntimeError::Stop {
                id: id.to_string(),
                source: e,
            }),
        }
    }

    async fn remove(&self, name: &str) -> Result<()> {
        let options = RemoveContainerOptionsBuilder::default().force(true).build();
        match self.client.remove_container(name, Some(options)).await {
            Ok(())
            | Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(()),
            Err(e) => Err(RuntimeError::Remove {
                name: name.to_owned(),
                source: e,
            }),
        }
    }

    async fn inspect(&self, id: &ResourceId) -> Result<ContainerStatus> {
        let info = self
            .client
            .inspect_container(id.as_str(), None)
            .await
            .map_err(|e| match e {
                bollard::errors::Error::DockerResponseServerError {
                    status_code: 404, ..
                } => RuntimeError::NotFound(id.to_string()),
                other => RuntimeError::Inspect {
                    id: id.to_string(),
                    source: other,
                },
            })?;

        let state = info.state.as_ref();
        let Some(state) = state else {
            return Ok(ContainerStatus::Starting);
        };

        if matches!(state.running, Some(true)) {
            if let Some(health) = &state.health {
                return Ok(match health.status {
                    Some(bollard::models::HealthStatusEnum::HEALTHY) => ContainerStatus::Healthy,
                    Some(bollard::models::HealthStatusEnum::UNHEALTHY) => {
                        ContainerStatus::Unhealthy
                    }
                    _ => ContainerStatus::Running,
                });
            }
            return Ok(ContainerStatus::Running);
        }

        if matches!(state.dead, Some(true))
            || state.status == Some(bollard::models::ContainerStateStatusEnum::EXITED)
        {
            #[allow(clippy::cast_possible_truncation)]
            let exit_code = state.exit_code.map(|c| c as i32);
            return Ok(ContainerStatus::Stopped { exit_code });
        }

        Ok(ContainerStatus::Starting)
    }

    async fn wait_healthy(&self, id: &ResourceId, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.inspect(id).await? {
                ContainerStatus::Healthy | ContainerStatus::Running => return Ok(()),
                ContainerStatus::Unhealthy => {
                    if Instant::now() >= deadline {
                        return Err(RuntimeError::Timeout {
                            operation: "wait_healthy",
                            after: timeout,
                        });
                    }
                }
                ContainerStatus::Starting => {}
                ContainerStatus::Stopped { exit_code } => {
                    return Err(RuntimeError::InvalidSpec(format!(
                        "container `{id}` exited with code {exit_code:?} before becoming healthy"
                    )));
                }
            }
            if Instant::now() >= deadline {
                return Err(RuntimeError::Timeout {
                    operation: "wait_healthy",
                    after: timeout,
                });
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Waits for the daemon to report the container as no longer running.
    ///
    /// The exit code is always `Some`: the daemon folds a death by signal into
    /// a status of `128 + n`, which cannot be told apart from a program that
    /// returned that number itself, so the code is reported as the daemon
    /// gives it rather than guessed at.
    async fn wait_exit(&self, id: &ResourceId) -> Result<Option<i32>> {
        let mut responses = Box::pin(self.client.wait_container(id.as_str(), None));
        let code = match responses.next().await {
            Some(Ok(response)) => response.status_code,
            // The wait stream reports a non-zero status as an error carrying
            // the code, which is an outcome here and not a failure to wait.
            Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => code,
            Some(Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404,
                ..
            }))
            | None => return Err(RuntimeError::NotFound(id.to_string())),
            Some(Err(source)) => {
                return Err(RuntimeError::Inspect {
                    id: id.to_string(),
                    source,
                });
            }
        };
        #[allow(clippy::cast_possible_truncation)]
        Ok(Some(code as i32))
    }

    async fn logs(&self, id: &ResourceId, follow: bool) -> Result<LogChunkStream> {
        let options = LogsOptionsBuilder::default()
            .follow(follow)
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .build();
        let stream = self.client.logs(id.as_str(), Some(options));
        let mapped: Pin<Box<dyn Stream<Item = Result<LogChunk>> + Send>> =
            Box::pin(stream.map(map_log_item));
        Ok(mapped)
    }
}

/// Splits an image reference into the `fromImage` and `tag` parameters the
/// image creation endpoint expects.
///
/// Splitting on a colon does not work here: a registry port introduces one
/// before the repository path, and a digest introduces one after it. A
/// digest pinned reference is passed through the tag parameter, which the
/// daemon accepts in place of a tag.
fn split_image_ref(image: &str) -> Result<(String, String)> {
    let reference = ImageReference::parse(image)
        .map_err(|source| RuntimeError::InvalidSpec(source.to_string()))?;
    let tag = reference
        .digest()
        .or_else(|| reference.tag())
        .unwrap_or(DEFAULT_TAG)
        .to_owned();
    Ok((reference.qualified_repository(), tag))
}

/// True when the daemon answered 404 for an image inspection.
#[allow(dead_code)] // Skeleton: used by `ensure_image` in the Green phase.
fn is_image_missing(error: &bollard::errors::Error) -> bool {
    let _ = error;
    false
}

/// Reference used to inspect the local store: `repo:tag` or `repo@digest`.
#[allow(dead_code)] // Skeleton: used by `ensure_image` in the Green phase.
fn local_image_reference(image: &str) -> Result<String> {
    let _ = image;
    Ok(String::new())
}

fn build_env(env: &HashMap<String, String>) -> Vec<String> {
    env.iter().map(|(k, v)| format!("{k}={v}")).collect()
}

/// Resolves every element of an `entrypoint` or `command` list against
/// `env`, turning a [`ContainerSpec`]'s `Vec<Argument>` into the plain
/// `Vec<String>` the container daemon expects.
///
/// A [`lightshuttle_spec::Argument::Literal`] is copied as-is. A
/// [`lightshuttle_spec::Argument::Secret`] is looked up by its environment
/// key in `env`, the same map `docker create` is handed, so the value
/// reaches the container exactly once: here, at the last possible moment
/// before the daemon call, never earlier in a struct that an exporter or a
/// log line might serialise.
///
/// # Errors
///
/// Returns [`RuntimeError::InvalidSpec`] when a `Secret` names a key absent
/// from `env`: an orphan reference is a defect in the spec that produced it,
/// not a container to start with a silently missing argument.
fn resolve_arguments(arguments: &[Argument], env: &HashMap<String, String>) -> Result<Vec<String>> {
    arguments
        .iter()
        .map(|argument| match argument {
            Argument::Literal(text) => Ok(text.clone()),
            Argument::Secret(key) => env.get(key).cloned().ok_or_else(|| {
                RuntimeError::InvalidSpec(format!(
                    "command references environment key `{key}` with no matching value in `env`"
                ))
            }),
        })
        .collect()
}

fn build_labels(project: &str, resource: &str) -> HashMap<String, String> {
    let mut labels = HashMap::with_capacity(2);
    labels.insert(LABEL_PROJECT.to_owned(), project.to_owned());
    labels.insert(LABEL_RESOURCE.to_owned(), resource.to_owned());
    labels
}

/// Docker label key set on every container managed by LightShuttle to
/// carry the manifest project name.
pub const LABEL_PROJECT: &str = "lightshuttle.project";

/// Docker label key set on every container to carry the manifest
/// resource name.
pub const LABEL_RESOURCE: &str = "lightshuttle.resource";

/// One entry returned by [`DockerRuntime::list_managed`].
#[derive(Debug, Clone)]
pub struct ManagedContainer {
    /// Container identifier.
    pub id: ResourceId,
    /// Resource name as declared in the manifest.
    pub resource: String,
    /// Current lifecycle status.
    pub status: ContainerStatus,
}

fn parse_summary_state(state: Option<&ContainerSummaryStateEnum>) -> ContainerStatus {
    match state {
        Some(ContainerSummaryStateEnum::RUNNING) => ContainerStatus::Running,
        Some(ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD) => {
            ContainerStatus::Stopped { exit_code: None }
        }
        _ => ContainerStatus::Starting,
    }
}

fn build_exposed_ports(ports: &[PortBinding]) -> Vec<String> {
    ports
        .iter()
        .map(|p| format!("{}/tcp", p.container_port))
        .collect()
}

/// Default host bind address for published ports.
///
/// Loopback by default so a dev machine never exposes managed services
/// (PostgreSQL, Redis, application ports) to the wider network. A
/// manifest that needs a broader bind must request it explicitly via
/// the `address:host:container` port mapping form.
const DEFAULT_HOST_BIND_ADDRESS: &str = "127.0.0.1";

/// Host alias entry giving every managed container a route back to the
/// developer's machine, and therefore to the native `process` resources
/// running on it.
///
/// Set unconditionally, on every container, including in projects that
/// declare no `process` resource at all. Docker Desktop wires this alias in
/// by itself, a bare Linux engine does not, and conditioning it on the
/// composition of the project would mean two code paths where one suffices.
/// The cost is accepted: the configuration of every started container gains
/// this entry.
const HOST_GATEWAY_ALIAS: &str = "host.docker.internal:host-gateway";

/// Address a native process binds to when no container needs to reach it, and
/// the only one a Docker Desktop daemon makes reachable from a container.
const LOOPBACK: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

/// Gateway address of a project network, as the daemon reports it.
///
/// A bridge network carries one IPAM configuration per address family. The
/// first entry that declares an IPv4 gateway is the one a container uses to
/// leave the network, and therefore the one a process must bind to for a
/// container to reach it.
fn project_network_gateway(network: &bollard::models::NetworkInspect) -> Option<IpAddr> {
    network
        .ipam
        .as_ref()?
        .config
        .as_ref()?
        .iter()
        .filter_map(|config| config.gateway.as_deref())
        .filter_map(|gateway| gateway.parse::<IpAddr>().ok())
        .find(IpAddr::is_ipv4)
}

fn build_host_config(ports: &[PortBinding], volumes: &[VolumeBinding]) -> HostConfig {
    let port_bindings = ports
        .iter()
        .map(|p| {
            let host_ip = p
                .host_address
                .clone()
                .unwrap_or_else(|| DEFAULT_HOST_BIND_ADDRESS.to_owned());
            let bindings = vec![BollardPortBinding {
                host_ip: Some(host_ip),
                host_port: Some(p.host_port.to_string()),
            }];
            (format!("{}/tcp", p.container_port), Some(bindings))
        })
        .collect::<HashMap<_, _>>();

    let binds: Vec<String> = volumes
        .iter()
        .filter_map(|v| match &v.source {
            VolumeSource::HostPath(path) => Some(format!("{path}:{}", v.target)),
            VolumeSource::Named(name) => Some(format!("{name}:{}", v.target)),
            VolumeSource::Anonymous => None,
        })
        .collect();

    HostConfig {
        port_bindings: Some(port_bindings),
        binds: if binds.is_empty() { None } else { Some(binds) },
        extra_hosts: Some(vec![HOST_GATEWAY_ALIAS.to_owned()]),
        ..Default::default()
    }
}

fn build_healthcheck(hc: &HealthcheckSpec) -> HealthConfig {
    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
    HealthConfig {
        test: Some(hc.test.clone()),
        interval: Some(hc.interval.as_nanos() as i64),
        timeout: Some(hc.timeout.as_nanos() as i64),
        retries: Some(i64::from(hc.retries)),
        start_period: Some(hc.start_period.as_nanos() as i64),
        ..Default::default()
    }
}

fn map_log_item(item: std::result::Result<LogOutput, bollard::errors::Error>) -> Result<LogChunk> {
    match item {
        Ok(LogOutput::StdErr { message }) => Ok(log_chunk(LogStream::Stderr, &message)),
        Ok(
            LogOutput::StdOut { message }
            | LogOutput::Console { message }
            | LogOutput::StdIn { message },
        ) => Ok(log_chunk(LogStream::Stdout, &message)),
        Err(e) => Err(RuntimeError::LogStream(e)),
    }
}

/// Build a [`LogChunk`], extracting the Docker emission timestamp from
/// the line prefix when present.
fn log_chunk(stream: LogStream, message: &[u8]) -> LogChunk {
    let (timestamp, bytes) = split_docker_timestamp(message);
    LogChunk {
        stream,
        timestamp,
        bytes,
    }
}

/// Split a Docker log line into its emission timestamp and payload.
///
/// With `timestamps: true`, Docker prepends each line with an RFC3339
/// nanosecond timestamp and a single space. When that prefix parses,
/// the real emission time is returned and the prefix is stripped from
/// the forwarded bytes. Otherwise the read time is used and the line is
/// forwarded verbatim.
fn split_docker_timestamp(message: &[u8]) -> (SystemTime, Vec<u8>) {
    if let Some(space) = message.iter().position(|&b| b == b' ')
        && let Ok(prefix) = std::str::from_utf8(&message[..space])
        && let Ok(ts) = prefix.parse::<jiff::Timestamp>()
        && let Some(system_time) = timestamp_to_system_time(ts)
    {
        let payload = message.get(space + 1..).unwrap_or(&[]).to_vec();
        return (system_time, payload);
    }
    (SystemTime::now(), message.to_vec())
}

/// Convert a `jiff` timestamp to a `SystemTime`, returning `None` for
/// pre-epoch instants (never produced by container logs).
fn timestamp_to_system_time(ts: jiff::Timestamp) -> Option<SystemTime> {
    let nanos = ts.as_nanosecond();
    if nanos < 0 {
        return None;
    }
    let secs = u64::try_from(nanos / 1_000_000_000).ok()?;
    let subsec = u32::try_from(nanos % 1_000_000_000).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::new(secs, subsec))
}

#[cfg(test)]
mod tests {
    use super::{
        HOST_GATEWAY_ALIAS, LABEL_PROJECT, PortBinding, build_host_config,
        ensure_network_ownership, is_image_missing, local_image_reference, network_name,
        resolve_arguments, split_image_ref,
    };
    use lightshuttle_spec::Argument;
    use std::collections::HashMap;

    #[test]
    fn missing_image_status_is_detected() {
        let status = |status_code: u16| bollard::errors::Error::DockerResponseServerError {
            status_code,
            message: "x".to_owned(),
        };
        assert!(is_image_missing(&status(404)));
        assert!(!is_image_missing(&status(500)));
        assert!(!is_image_missing(&status(401)));
    }

    #[test]
    fn local_reference_uses_digest_separator_for_digest() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let pinned = local_image_reference(&format!("docker.io/library/alpine@{digest}"))
            .expect("digest reference resolves");
        assert!(pinned.ends_with(&format!("@{digest}")), "got: {pinned}");

        let tagged = local_image_reference("myapp:dev").expect("tag reference resolves");
        assert!(tagged.ends_with("myapp:dev"), "got: {tagged}");

        let untagged = local_image_reference("myapp").expect("bare reference resolves");
        assert!(untagged.ends_with("myapp:latest"), "got: {untagged}");
    }

    fn network_for(project: &str) -> String {
        network_name(project).unwrap_or_else(|error| {
            panic!("`{project}` should yield a network name, got {error}");
        })
    }

    fn labels_owned_by(project: &str) -> HashMap<String, String> {
        let mut labels = HashMap::new();
        labels.insert(LABEL_PROJECT.to_owned(), project.to_owned());
        labels
    }

    /// Both names were sanitised onto `lightshuttle-foo-bar`, so two separate
    /// projects attached their containers to one network and could reach each
    /// other, defeating the documented per-project isolation.
    #[test]
    fn two_projects_differing_only_by_separator_get_two_networks() {
        assert_ne!(network_for("foo_bar"), network_for("foo-bar"));
    }

    #[test]
    fn a_project_name_that_is_already_a_label_keeps_its_network_name() {
        assert_eq!(network_for("shop"), "lightshuttle-shop");
    }

    #[test]
    fn an_existing_network_owned_by_this_project_is_reused() {
        let labels = labels_owned_by("shop");
        assert!(
            ensure_network_ownership("lightshuttle-shop", "shop", Some(&labels)).is_ok(),
            "a network this project created must be reusable"
        );
    }

    #[test]
    fn an_existing_network_owned_by_another_project_is_refused() {
        let labels = labels_owned_by("other");
        let error = ensure_network_ownership("lightshuttle-shop", "shop", Some(&labels))
            .expect_err("a foreign network must not be shared");

        assert!(
            error.to_string().contains("other"),
            "the diagnostic should name the owner, got: {error}"
        );
    }

    /// A network created by hand, or by a version that predates the label,
    /// carries no ownership marker. Attaching to it silently would put the
    /// project on a network nobody owns.
    #[test]
    fn an_existing_unlabelled_network_is_refused() {
        assert!(ensure_network_ownership("lightshuttle-shop", "shop", None).is_err());
    }

    /// A syntactically valid digest, so the test is about the split and not
    /// about digest validation.
    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn pull_target(image: &str) -> (String, String) {
        split_image_ref(image).unwrap_or_else(|error| {
            panic!("`{image}` should split, got {error}");
        })
    }

    #[test]
    fn a_bare_reference_pulls_the_default_tag() {
        assert_eq!(
            pull_target("postgres"),
            ("postgres".to_owned(), "latest".to_owned())
        );
    }

    /// Splitting on the first colon turned the registry port into the tag, so
    /// the pull targeted `registry.example.com` with a tag of
    /// `5000/team/api:1.2`, a repository that does not exist.
    #[test]
    fn a_registry_port_does_not_become_the_tag() {
        assert_eq!(
            pull_target("registry.example.com:5000/team/api:1.2"),
            (
                "registry.example.com:5000/team/api".to_owned(),
                "1.2".to_owned()
            )
        );
    }

    #[test]
    fn an_untagged_reference_on_a_ported_registry_pulls_the_default_tag() {
        assert_eq!(
            pull_target("registry.example.com:5000/team/api"),
            (
                "registry.example.com:5000/team/api".to_owned(),
                "latest".to_owned()
            )
        );
    }

    /// The daemon accepts a digest where a tag is expected, which is how a
    /// pinned reference stays pinned across the split.
    #[test]
    fn a_digest_pinned_reference_keeps_its_digest() {
        assert_eq!(
            pull_target(&format!("alpine@{DIGEST}")),
            ("alpine".to_owned(), DIGEST.to_owned())
        );
    }

    #[test]
    fn a_malformed_reference_is_reported_rather_than_pulled() {
        assert!(split_image_ref("Postgres:16").is_err());
    }

    fn host_ip_for(ports: &[PortBinding], key: &str) -> Option<String> {
        let config = build_host_config(ports, &[]);
        config
            .port_bindings
            .and_then(|map| map.get(key).cloned())
            .flatten()
            .and_then(|bindings| bindings.into_iter().next())
            .and_then(|binding| binding.host_ip)
    }

    #[test]
    fn unspecified_address_binds_to_loopback() {
        let ports = vec![PortBinding::new(5432, None, 5432, crate::PortScheme::Http)];
        assert_eq!(
            host_ip_for(&ports, "5432/tcp").as_deref(),
            Some("127.0.0.1")
        );
    }

    #[test]
    fn explicit_address_is_preserved() {
        let ports = vec![PortBinding::new(
            80,
            Some("0.0.0.0".to_owned()),
            8080,
            crate::PortScheme::Http,
        )];
        assert_eq!(host_ip_for(&ports, "80/tcp").as_deref(), Some("0.0.0.0"));
    }

    /// Every container this runtime starts must be able to reach a native
    /// `process` resource on the developer's machine. Docker only resolves
    /// `host.docker.internal` inside a container whose configuration carries
    /// the alias explicitly: Docker Desktop adds it on its own, a bare Linux
    /// engine does not.
    ///
    /// `build_host_config` is the single place that configuration is built,
    /// and `start` calls it for every container without exception, so this is
    /// the whole of the guarantee, provable without a daemon.
    #[test]
    fn a_container_host_config_carries_the_host_gateway_alias() {
        let ports = vec![PortBinding::new(5432, None, 5432, crate::PortScheme::Http)];
        let config = build_host_config(&ports, &[]);
        assert_eq!(
            config.extra_hosts.as_deref(),
            Some([HOST_GATEWAY_ALIAS.to_owned()].as_slice())
        );
    }

    /// The alias is not conditioned on the project declaring a `process`
    /// resource: it is set on the barest container there is, in a project
    /// this function knows nothing about.
    ///
    /// That ignorance is the point. `build_host_config` receives ports and
    /// volumes and nothing else, so a condition on what else the project
    /// holds is not expressible here at all. A version that tried would have
    /// to take a new parameter, which this test would stop compiling.
    #[test]
    fn the_alias_is_set_on_a_container_with_no_ports_and_no_volumes() {
        let config = build_host_config(&[], &[]);
        assert_eq!(
            config.extra_hosts.as_deref(),
            Some([HOST_GATEWAY_ALIAS.to_owned()].as_slice())
        );
    }

    #[test]
    fn timestamped_line_parses_emission_time_and_strips_prefix() {
        use std::time::SystemTime;

        let (ts, payload) =
            super::split_docker_timestamp(b"2024-01-01T12:34:56.789012345Z hello world");

        let elapsed = ts
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("post-epoch");
        assert_eq!(elapsed.as_secs(), 1_704_112_496);
        // SystemTime resolution is platform dependent (100ns on Windows),
        // so compare the sub-second part at microsecond granularity.
        assert_eq!(elapsed.subsec_micros(), 789_012);
        assert_eq!(payload, b"hello world");
    }

    #[test]
    fn timestamped_line_without_payload_yields_empty_bytes() {
        // Docker still emits the trailing space then the (empty) line.
        let (_ts, payload) = super::split_docker_timestamp(b"2024-01-01T00:00:00Z \n");
        assert_eq!(payload, b"\n");
    }

    #[test]
    fn untimestamped_line_is_forwarded_verbatim() {
        // A leading token that is not an RFC3339 timestamp falls back to
        // the read time and forwards every byte, including the token.
        let input = b"not-a-timestamp hello world";
        let (_ts, payload) = super::split_docker_timestamp(input);
        assert_eq!(payload, input);
    }

    #[test]
    fn line_without_space_is_forwarded_verbatim() {
        let input = b"singletoken";
        let (_ts, payload) = super::split_docker_timestamp(input);
        assert_eq!(payload, input);
    }

    #[test]
    fn resolve_arguments_copies_a_literal_verbatim() {
        let env = HashMap::new();
        let resolved = resolve_arguments(&[Argument::literal("redis-server")], &env)
            .expect("a literal always resolves");
        assert_eq!(resolved, vec!["redis-server".to_owned()]);
    }

    #[test]
    fn resolve_arguments_looks_up_a_secret_by_its_environment_key() {
        let mut env = HashMap::new();
        env.insert("REDIS_PASSWORD".to_owned(), "s3cret".to_owned());
        let resolved = resolve_arguments(
            &[
                Argument::literal("redis-server"),
                Argument::literal("--requirepass"),
                Argument::secret("REDIS_PASSWORD"),
            ],
            &env,
        )
        .expect("the secret key is present in env");
        assert_eq!(
            resolved,
            vec![
                "redis-server".to_owned(),
                "--requirepass".to_owned(),
                "s3cret".to_owned(),
            ]
        );
    }

    /// A `Secret` naming a key `docker create` will never be handed (the
    /// spec that produced it is inconsistent) must be refused, not started
    /// with the literal reference or an empty string silently standing in
    /// for the credential.
    #[test]
    fn resolve_arguments_refuses_a_secret_with_no_matching_environment_key() {
        let env = HashMap::new();
        let error = resolve_arguments(&[Argument::secret("REDIS_PASSWORD")], &env)
            .expect_err("an orphan secret reference must not silently resolve");
        assert!(
            error.to_string().contains("REDIS_PASSWORD"),
            "the diagnostic should name the missing key, got: {error}"
        );
    }

    /// `build_tar_archive` walks the context with `follow_links(false)`, so a
    /// symlink entry must be read back from the produced tar rather than
    /// resolved from the source tree: only the archive proves what a build
    /// actually sends to the daemon.
    ///
    /// Symlink creation is a Unix filesystem call; the whole module is
    /// skipped on Windows rather than left to fail there.
    #[cfg(unix)]
    mod symlink_archive {
        use super::super::build_tar_archive;
        use std::borrow::Cow;
        use std::collections::HashMap;
        use std::io::Read;
        use std::os::unix::fs::symlink;
        use std::path::{Path, PathBuf};

        /// A single entry read back from a tar archive: its type, its link
        /// target when it is a symlink, and its raw content bytes.
        struct ArchivedEntry {
            entry_type: tar::EntryType,
            link_name: Option<PathBuf>,
            contents: Vec<u8>,
        }

        /// Parses every entry out of a tar archive built by
        /// `build_tar_archive`, keyed by its path within the archive.
        fn read_archive(bytes: &[u8]) -> HashMap<PathBuf, ArchivedEntry> {
            let mut archive = tar::Archive::new(bytes);
            let mut entries = HashMap::new();
            for entry in archive.entries().expect("tar archive is readable") {
                let mut entry = entry.expect("tar entry is readable");
                let entry_type = entry.header().entry_type();
                let link_name = entry
                    .link_name()
                    .expect("link name is readable")
                    .map(Cow::into_owned);
                let path = entry.path().expect("entry path is readable").into_owned();
                let mut contents = Vec::new();
                entry
                    .read_to_end(&mut contents)
                    .expect("entry contents are readable");
                entries.insert(
                    path,
                    ArchivedEntry {
                        entry_type,
                        link_name,
                        contents,
                    },
                );
            }
            entries
        }

        #[test]
        fn file_symlink_is_archived_as_a_link_to_its_target() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("real.txt"), b"real").expect("target written");
            symlink("real.txt", context.path().join("file_link")).expect("symlink created");

            let archive = build_tar_archive(context.path()).expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("file_link"))
                .expect("file_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("real.txt")));

            let target = entries
                .get(Path::new("real.txt"))
                .expect("real.txt is archived");
            assert_eq!(target.entry_type, tar::EntryType::Regular);
        }

        #[test]
        fn directory_symlink_is_archived_as_a_link_and_not_descended() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::create_dir(context.path().join("realdir")).expect("realdir created");
            std::fs::write(context.path().join("realdir").join("a.txt"), b"a")
                .expect("a.txt written");
            symlink("realdir", context.path().join("dir_link")).expect("symlink created");

            let archive = build_tar_archive(context.path()).expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("dir_link"))
                .expect("dir_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("realdir")));

            assert!(
                entries
                    .keys()
                    .all(|path| !path.to_string_lossy().starts_with("dir_link/")),
                "no entry should descend into the linked directory"
            );
        }

        #[test]
        fn symlink_leaving_the_context_is_archived_verbatim() {
            let parent = tempfile::tempdir().expect("temp dir created");
            let context_path = parent.path().join("ctx");
            std::fs::create_dir(&context_path).expect("context dir created");

            let marker = b"outside-context-marker";
            std::fs::write(parent.path().join("outside.txt"), marker)
                .expect("outside file written");
            symlink("../outside.txt", context_path.join("up_link")).expect("symlink created");

            let archive = build_tar_archive(&context_path).expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("up_link"))
                .expect("up_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("../outside.txt")));

            for entry in entries.values() {
                assert!(
                    !entry
                        .contents
                        .windows(marker.len())
                        .any(|window| window == marker),
                    "outside.txt content must never enter the archive"
                );
            }
        }

        #[test]
        fn absolute_symlink_is_archived_verbatim() {
            let context = tempfile::tempdir().expect("temp dir created");
            let target = "/etc/os-release";
            symlink(target, context.path().join("abs_link")).expect("symlink created");

            let archive = build_tar_archive(context.path()).expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("abs_link"))
                .expect("abs_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new(target)));
        }

        #[test]
        fn broken_symlink_is_archived_verbatim() {
            let context = tempfile::tempdir().expect("temp dir created");
            symlink("missing.txt", context.path().join("broken_link")).expect("symlink created");

            let archive = build_tar_archive(context.path()).expect("archive builds without error");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("broken_link"))
                .expect("broken_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new("missing.txt")));
        }

        #[test]
        fn dockerignore_excludes_a_symlink_path() {
            let context = tempfile::tempdir().expect("temp dir created");
            std::fs::write(context.path().join("real.txt"), b"real").expect("target written");
            symlink("real.txt", context.path().join("file_link")).expect("symlink created");
            std::fs::write(context.path().join(".dockerignore"), b"file_link\n")
                .expect("dockerignore written");

            let archive = build_tar_archive(context.path()).expect("archive builds");
            let entries = read_archive(&archive);

            assert!(
                !entries.contains_key(Path::new("file_link")),
                "an ignored symlink must not be archived"
            );
            assert!(
                entries.contains_key(Path::new("real.txt")),
                "the ignore pattern must not remove the linked file itself"
            );
        }

        #[test]
        fn long_symlink_target_is_archived() {
            let context = tempfile::tempdir().expect("temp dir created");
            let target = "a".repeat(150);
            symlink(&target, context.path().join("long_link")).expect("symlink created");

            let archive = build_tar_archive(context.path()).expect("archive builds");
            let entries = read_archive(&archive);

            let link = entries
                .get(Path::new("long_link"))
                .expect("long_link is archived");
            assert_eq!(link.entry_type, tar::EntryType::Symlink);
            assert_eq!(link.link_name.as_deref(), Some(Path::new(target.as_str())));
        }
    }
}
