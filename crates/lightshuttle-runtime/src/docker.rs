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
use std::time::{Duration, Instant, SystemTime};

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::models::{
    ContainerCreateBody, ContainerSummaryStateEnum, EndpointSettings, HealthConfig, HostConfig,
    NetworkCreateRequest, NetworkingConfig, PortBinding as BollardPortBinding, VolumeCreateRequest,
};
use bollard::query_parameters::{
    BuildImageOptionsBuilder, BuilderVersion, CreateContainerOptionsBuilder,
    CreateImageOptionsBuilder, ListContainersOptionsBuilder, ListNetworksOptionsBuilder,
    ListVolumesOptionsBuilder, LogsOptionsBuilder, RemoveContainerOptionsBuilder,
    StartContainerOptions, StopContainerOptionsBuilder,
};
use bytes::Bytes;
use futures::stream::{Stream, StreamExt};

use lightshuttle_manifest::{DnsName, ImageReference};

use crate::build_context::build_tar_archive;
use crate::build_session::next_build_session_id;
use crate::error::{Result, RuntimeError};
use crate::host_reachability::{HostReachability, MissingGateway};
use crate::instance_listing::{ListedInstance, group_by_instance, refuse_other_worktree};
use crate::instance_sweep::InstanceInventory;
use crate::managed_volume::{ManagedVolume, check_volume_owner, is_managed_binding};
use crate::removal_outcome::is_already_removed;
use crate::runtime::{
    ContainerStatus, LogChunk, LogChunkStream, LogStream, PublishedPort, ResourceId,
    ResourceRuntime,
};
use lightshuttle_spec::{
    Argument, HealthcheckSpec, ImageSource, InstanceScope, LABEL_INSTANCE, LABEL_STACK,
    PortBinding, ResourceSpec, VolumeBinding, VolumeSource,
};

const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Tag assumed when a reference carries none, matching the daemon default.
const DEFAULT_TAG: &str = "latest";

/// Prefix every LightShuttle managed Docker network carries.
const NETWORK_PREFIX: &str = "lightshuttle-";

/// Owner reported for a container that carries no project label at all.
const UNLABELLED_OWNER: &str = "(unlabelled)";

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
    /// Decides how containers of the instance `scope` describes reach the host.
    ///
    /// The one decision behind both the address a native process binds to and
    /// the alias every container receives, so the two cannot diverge. Without
    /// a project network nothing is asking to reach the process and the
    /// loopback is the most closed address that meets the need.
    async fn host_reachability(
        &self,
        scope: &InstanceScope,
    ) -> Result<std::result::Result<HostReachability, MissingGateway>> {
        let name = network_name(scope)?;
        let (project_gateway, has_project_network) =
            probe_project_network(self.client.inspect_network(&name, None).await)
                .map_err(|source| RuntimeError::NetworkCreate { name, source })?;

        let is_docker_desktop = is_docker_desktop(
            self.client
                .info()
                .await
                .map_err(RuntimeError::Connect)?
                .operating_system
                .as_deref(),
        );

        Ok(HostReachability::decide(
            is_docker_desktop,
            project_gateway,
            has_project_network,
        ))
    }

    /// Address a native process of the instance `scope` describes binds to.
    ///
    /// # Errors
    ///
    /// Fails with [`RuntimeError::InvalidSpec`] when a bare engine reports a
    /// project network with no IPv4 gateway: a process then has nothing to
    /// bind to that a container could reach.
    async fn bind_address_for(&self, scope: &InstanceScope) -> Result<IpAddr> {
        self.host_reachability(scope)
            .await?
            .map(HostReachability::process_bind_address)
            .map_err(|MissingGateway| {
                RuntimeError::InvalidSpec(format!(
                    "the project network of `{}` reports no gateway address, so a native process has nothing to bind to that a container could reach",
                    scope.effective_name()
                ))
            })
    }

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
        let local_reference = local_image_reference(image)?;
        match self
            .client
            .inspect_image(
                &local_reference,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        {
            Ok(_) => return Ok(()),
            Err(error) if is_image_missing(&error) => {}
            Err(source) => {
                return Err(RuntimeError::Inspect {
                    id: image.to_owned(),
                    source,
                });
            }
        }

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
    /// let scope = lightshuttle_runtime::InstanceScope::primary("myapp");
    /// let containers = runtime.list_managed(&scope).await?;
    /// for c in &containers {
    ///     println!("{}: {:?}", c.resource, c.status);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_managed(&self, scope: &InstanceScope) -> Result<Vec<ManagedContainer>> {
        let mut containers: Vec<_> = self
            .containers_labelled(LABEL_PROJECT, &scope.effective_name())
            .await?
            .into_iter()
            .map(|(_, container)| container)
            .collect();
        containers.sort_by(|a, b| a.resource.cmp(&b.resource));
        Ok(containers)
    }

    /// Lists the instances of the stack `project` that have containers or a
    /// network on the daemon: the primary first, then the forks by key.
    ///
    /// A fork that was stopped has neither, and one made only of native
    /// processes never had any: neither is listed.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Inspect`] when the daemon cannot list
    /// containers or networks.
    pub async fn list_instances(&self, project: &str) -> Result<Vec<ListedInstance>> {
        let mut objects = Vec::new();
        for key in [LABEL_PROJECT, LABEL_STACK] {
            let containers = self.containers_labelled(key, project).await?;
            objects.extend(
                containers
                    .into_iter()
                    .map(|(labels, container)| (labels, Some(container))),
            );
            let networks = self.networks_labelled(key, project).await?;
            objects.extend(networks.into_iter().map(|labels| (labels, None)));
        }
        Ok(group_by_instance(objects))
    }

    /// Labels of every network that carries `key=value`.
    async fn networks_labelled(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<HashMap<String, String>>> {
        let options = ListNetworksOptionsBuilder::default()
            .filters(&label_filter(key, value))
            .build();
        let networks = self
            .client
            .list_networks(Some(options))
            .await
            .map_err(|source| RuntimeError::Inspect {
                id: format!("networks with {key}={value}"),
                source,
            })?;
        Ok(networks
            .into_iter()
            .map(|network| network.labels.unwrap_or_default())
            .collect())
    }

    /// Every container that carries `key=value`, running or not, with its
    /// labels.
    async fn containers_labelled(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<(HashMap<String, String>, ManagedContainer)>> {
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&label_filter(key, value))
            .build();
        let summaries = self
            .client
            .list_containers(Some(options))
            .await
            .map_err(|source| RuntimeError::Inspect {
                id: format!("containers with {key}={value}"),
                source,
            })?;
        Ok(summaries
            .into_iter()
            .filter_map(|summary| {
                let id = ResourceId::new(summary.id?);
                let labels = summary.labels.unwrap_or_default();
                let container = ManagedContainer {
                    id,
                    resource: labels
                        .get(LABEL_RESOURCE)
                        .cloned()
                        .unwrap_or_else(|| "<unknown>".to_owned()),
                    status: parse_summary_state(summary.state.as_ref()),
                    instance: labels.get(LABEL_INSTANCE).cloned(),
                };
                Some((labels, container))
            })
            .collect())
    }

    async fn build_image(
        &self,
        context: &str,
        dockerfile: &str,
        build_args: &HashMap<String, String>,
        target: Option<&str>,
        tag: &str,
    ) -> Result<()> {
        let context_owned = context.to_owned();
        let dockerfile_owned = dockerfile.to_owned();
        let tar_bytes = tokio::task::spawn_blocking(move || {
            build_tar_archive(Path::new(&context_owned), &dockerfile_owned)
        })
        .await
        .map_err(|join_err| {
            RuntimeError::InvalidSpec(format!("tar build task panicked: {join_err}"))
        })??;

        let session_id = next_build_session_id();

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

/// The resource a listed volume stands for, when it is a managed volume of
/// the instance `scope` describes.
///
/// The label filter of the daemon is not the whole guard: a volume is the
/// instance's only when its name is the one the instance derives for the
/// resource its label names. That equality is what keeps a fork from adopting
/// a volume of the primary, and the primary from adopting one of a fork, even
/// if a label were copied onto the wrong volume.
fn owned_volume_resource(
    scope: &InstanceScope,
    name: &str,
    labels: &HashMap<String, String>,
) -> Option<String> {
    let resource = labels.get(LABEL_RESOURCE)?;
    (name == scope.managed_volume_name(resource)).then(|| resource.clone())
}

/// Daemon filter on one label.
fn label_filter(key: &str, value: &str) -> HashMap<String, Vec<String>> {
    HashMap::from([("label".to_owned(), vec![format!("{key}={value}")])])
}

/// Build the Docker network name for an instance.
///
/// Derived from the effective name through the canonical DNS normalisation,
/// which is injective: `foo_bar` and `foo-bar` used to map onto the same
/// name, so two separately named projects attached their containers to one
/// network and could reach each other.
///
/// # Errors
///
/// Returns [`RuntimeError::InvalidSpec`] when the effective name is empty.
fn network_name(scope: &InstanceScope) -> Result<String> {
    let label = DnsName::from_manifest_name(&scope.effective_name())
        .map_err(|source| RuntimeError::InvalidSpec(source.to_string()))?;
    Ok(format!("{NETWORK_PREFIX}{}", label.as_str()))
}

/// Rejects a network that carries this name but belongs to something else.
///
/// A name being free of collisions between instances does not make it free of
/// collisions with the rest of the host: a network created by hand, or by an
/// older version, can carry the same name. Attaching to it would silently
/// place the instance on a network nobody owns.
///
/// A fork with the same key started from another directory is refused too.
/// The name of the network is unique on the daemon, so of two forks started at
/// the same time only one gets it.
fn ensure_network_ownership(
    name: &str,
    scope: &InstanceScope,
    labels: Option<&HashMap<String, String>>,
) -> Result<()> {
    if let Some(labels) = labels.filter(|labels| scope.owns(labels)) {
        return refuse_other_worktree(scope, labels);
    }
    let owner = labels.and_then(|labels| labels.get(LABEL_PROJECT));
    Err(RuntimeError::InvalidSpec(match owner {
        Some(owner) => format!(
            "network `{name}` already exists and belongs to project `{owner}`, not `{}`. Remove it, or rename one of the two projects.",
            scope.effective_name()
        ),
        None => format!(
            "network `{name}` already exists and was not created by LightShuttle. Remove it, or rename the project, rather than sharing a network of unknown ownership."
        ),
    }))
}

impl InstanceInventory for DockerRuntime {
    async fn list_managed(&self, scope: &InstanceScope) -> Result<Vec<ManagedContainer>> {
        Self::list_managed(self, scope).await
    }
}

impl ResourceRuntime for DockerRuntime {
    async fn ensure_instance_network(&self, scope: &InstanceScope) -> Result<()> {
        let name = network_name(scope)?;

        match self.client.inspect_network(&name, None).await {
            Ok(existing) => {
                return ensure_network_ownership(&name, scope, existing.labels.as_ref());
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {}
            Err(e) => return Err(RuntimeError::NetworkCreate { name, source: e }),
        }

        let config = NetworkCreateRequest {
            name: name.clone(),
            driver: Some("bridge".to_owned()),
            labels: Some(scope.labels()),
            ..Default::default()
        };
        match self.client.create_network(config).await {
            Ok(_) => Ok(()),
            // 409 = a network of this name was created since the inspection.
            // A concurrent start of this instance is fine; anything else that
            // took the name is not shared.
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 409, ..
            }) => match self.client.inspect_network(&name, None).await {
                Ok(existing) => ensure_network_ownership(&name, scope, existing.labels.as_ref()),
                Err(e) => Err(RuntimeError::NetworkCreate { name, source: e }),
            },
            Err(e) => Err(RuntimeError::NetworkCreate { name, source: e }),
        }
    }

    async fn teardown_instance_network(&self, scope: &InstanceScope) -> Result<()> {
        let name = network_name(scope)?;

        // Never remove a network this instance does not own. A name collision
        // with something else on the host must not turn a teardown into
        // collateral damage.
        match self.client.inspect_network(&name, None).await {
            Ok(existing) => ensure_network_ownership(&name, scope, existing.labels.as_ref())?,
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

    async fn process_bind_address(&self, scope: &InstanceScope) -> Result<IpAddr> {
        self.bind_address_for(scope).await
    }

    async fn published_ports(&self, id: &ResourceId) -> Result<Vec<PublishedPort>> {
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
        Ok(info
            .network_settings
            .as_ref()
            .and_then(|settings| settings.ports.as_ref())
            .map(crate::published_ports::published_tcp_ports)
            .unwrap_or_default())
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

        let scope = spec.scope();
        self.ensure_instance_network(scope).await?;
        self.ensure_managed_volumes(scope, &spec.resource, &spec.volumes)
            .await?;

        let net = network_name(scope)?;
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

        let host_alias =
            HostReachability::container_host_alias_or_default(self.host_reachability(scope).await?);
        let host_config = build_host_config(&spec.ports, &spec.volumes, &host_alias);
        let exposed_ports = build_exposed_ports(&spec.ports);
        let env = build_env(&spec.env);
        let healthcheck = spec.healthcheck.as_ref().map(build_healthcheck);
        let labels = scope.resource_labels(&spec.resource);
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

    /// Removes the container `name`, forcing it and its anonymous volumes,
    /// once `scope` is known to own it. A container that is absent or already
    /// being removed is `Ok`; one owned by another instance is refused and
    /// left untouched.
    async fn remove(&self, name: &str, scope: &InstanceScope) -> Result<()> {
        let existing = match self.client.inspect_container(name, None).await {
            Ok(existing) => existing,
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => return Ok(()),
            Err(source) => {
                return Err(RuntimeError::Remove {
                    name: name.to_owned(),
                    source,
                });
            }
        };
        let labels = existing
            .config
            .and_then(|config| config.labels)
            .unwrap_or_default();
        if !scope.owns(&labels) {
            return Err(RuntimeError::NotOwned {
                name: name.to_owned(),
                owner: labels
                    .get(LABEL_PROJECT)
                    .cloned()
                    .unwrap_or_else(|| UNLABELLED_OWNER.to_owned()),
            });
        }
        refuse_other_worktree(scope, &labels)?;
        // Delete by the id that was inspected: a container recreated under the
        // same name in the meantime has another id and is left alone. Without
        // an id there is nothing safe to delete by, and falling back to the
        // name would reopen that race, so the removal fails closed.
        let Some(target) = existing.id.as_deref() else {
            return Err(RuntimeError::Remove {
                name: name.to_owned(),
                source: missing_id_error(name),
            });
        };
        let options = remove_options();
        match self.client.remove_container(target, Some(options)).await {
            Ok(()) => Ok(()),
            Err(e) if is_already_removed(&e) => Ok(()),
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
            let health = state.health.as_ref().and_then(|health| health.status);
            return Ok(crate::health_status::running_status(
                health,
                crate::health_status::declares_probe(&info),
            ));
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
fn is_image_missing(error: &bollard::errors::Error) -> bool {
    matches!(
        error,
        bollard::errors::Error::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

/// Reference used to inspect the local store: `repo:tag` or `repo@digest`.
fn local_image_reference(image: &str) -> Result<String> {
    let reference = ImageReference::parse(image)
        .map_err(|source| RuntimeError::InvalidSpec(source.to_string()))?;
    let repository = reference.qualified_repository();
    Ok(match reference.digest() {
        Some(digest) => format!("{repository}@{digest}"),
        None => format!("{repository}:{}", reference.tag().unwrap_or(DEFAULT_TAG)),
    })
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

pub use lightshuttle_spec::{LABEL_PROJECT, LABEL_RESOURCE};

/// One entry returned by [`DockerRuntime::list_managed`].
#[derive(Debug, Clone)]
pub struct ManagedContainer {
    /// Container identifier.
    pub id: ResourceId,
    /// Resource name as declared in the manifest.
    pub resource: String,
    /// Current lifecycle status.
    pub status: ContainerStatus,
    /// Key of the fork the container belongs to, read from its
    /// `lightshuttle.instance` label. `None` for the primary instance and for
    /// containers created before forks existed.
    pub instance: Option<String>,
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

/// Reads what a network inspection says about the project network: its IPv4
/// gateway, and whether the network exists at all.
///
/// A 404 means the network is not created yet, which is a normal state before
/// the first container starts; any other failure is a daemon problem.
fn probe_project_network(
    inspected: std::result::Result<bollard::models::NetworkInspect, bollard::errors::Error>,
) -> std::result::Result<(Option<IpAddr>, bool), bollard::errors::Error> {
    match inspected {
        Ok(existing) => Ok((project_network_gateway(&existing), true)),
        Err(bollard::errors::Error::DockerResponseServerError {
            status_code: 404, ..
        }) => Ok((None, false)),
        Err(source) => Err(source),
    }
}

/// Whether the daemon identifies itself as Docker Desktop.
///
/// Measured on 2026-09-26: a Docker Desktop daemon reports `Docker Desktop`
/// as its operating system, on Windows as on macOS. `OSType` does not
/// discriminate, because Desktop runs a Linux virtual machine and reports
/// `linux` too. A daemon that does not identify itself as Desktop is treated
/// as a bare Linux engine: if that guess is wrong the bind fails loudly
/// instead of leaving the process unreachable.
fn is_docker_desktop(operating_system: Option<&str>) -> bool {
    operating_system.is_some_and(|system| system.contains("Docker Desktop"))
}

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

/// Host configuration of a project container.
///
/// `host_alias` is set unconditionally, on every container, including in
/// projects that declare no `process` resource: it is the `extra_hosts` entry
/// that makes `host.docker.internal` resolve to the host, decided once per
/// project by [`HostReachability`].
fn build_host_config(
    ports: &[PortBinding],
    volumes: &[VolumeBinding],
    host_alias: &str,
) -> HostConfig {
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
        extra_hosts: Some(vec![host_alias.to_owned()]),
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

/// Docker label marking a volume created for a managed resource.
pub const LABEL_MANAGED_VOLUME: &str = "lightshuttle.managed-volume";

/// Names of the resources whose managed data volume is among `volumes`, for
/// `project`, in the order given.
///
/// The resource is read from the volume label, never parsed out of the name.
#[must_use]
pub fn resources_of_managed_volumes<'a>(
    scope: &InstanceScope,
    volumes: &'a [ManagedVolume],
) -> Vec<&'a str> {
    let owner = scope.effective_name();
    volumes
        .iter()
        .filter(|volume| volume.project == owner)
        .map(|volume| volume.resource.as_str())
        .collect()
}

/// The error raised when an inspected container carries no id, so that no safe
/// target for the delete exists.
fn missing_id_error(name: &str) -> bollard::errors::Error {
    bollard::errors::Error::DockerResponseServerError {
        status_code: 500,
        message: format!(
            "the daemon returned container `{name}` without an id, refusing to delete it by name"
        ),
    }
}

/// Options every container removal uses.
///
/// The removal is forced and deletes the anonymous volumes of the container.
/// A named volume is never deleted by this option, so managed data survives.
fn remove_options() -> bollard::query_parameters::RemoveContainerOptions {
    RemoveContainerOptionsBuilder::default()
        .force(true)
        .v(true)
        .build()
}

impl DockerRuntime {
    /// Lists the managed data volumes of the instance `scope` describes, by
    /// label.
    ///
    /// # Errors
    ///
    /// Returns an error when the daemon cannot list volumes.
    pub async fn list_managed_volumes(&self, scope: &InstanceScope) -> Result<Vec<ManagedVolume>> {
        let project = scope.effective_name();
        let mut filters: HashMap<String, Vec<String>> = HashMap::new();
        filters.insert(
            "label".to_owned(),
            vec![
                format!("{LABEL_PROJECT}={project}"),
                format!("{LABEL_MANAGED_VOLUME}=true"),
            ],
        );
        let options = ListVolumesOptionsBuilder::default()
            .filters(&filters)
            .build();
        let listing = self
            .client
            .list_volumes(Some(options))
            .await
            .map_err(|source| RuntimeError::Inspect {
                id: format!("volumes of project={project}"),
                source,
            })?;
        let mut volumes: Vec<ManagedVolume> = listing
            .volumes
            .unwrap_or_default()
            .into_iter()
            .filter_map(|volume| {
                let resource = owned_volume_resource(scope, &volume.name, &volume.labels)?;
                Some(ManagedVolume {
                    name: volume.name,
                    project: project.clone(),
                    resource,
                })
            })
            .collect();
        volumes.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(volumes)
    }

    /// Removes one managed volume. An absent volume is `Ok`.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::RemoveVolume`] when the daemon refuses.
    pub async fn remove_volume(&self, name: &str) -> Result<()> {
        match self
            .client
            .remove_volume(name, None::<bollard::query_parameters::RemoveVolumeOptions>)
            .await
        {
            Ok(())
            | Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(()),
            Err(source) => Err(RuntimeError::RemoveVolume {
                name: name.to_owned(),
                source,
            }),
        }
    }

    /// Creates, with the labels that make it discoverable, every managed
    /// volume `volumes` binds. A volume that already exists is kept as it is,
    /// so the data survives; a bind to a plain `name:target` would create it
    /// without labels.
    async fn ensure_managed_volumes(
        &self,
        scope: &InstanceScope,
        resource: &str,
        volumes: &[VolumeBinding],
    ) -> Result<()> {
        for binding in volumes {
            let VolumeSource::Named(name) = &binding.source else {
                continue;
            };
            if !is_managed_binding(scope, resource, name) {
                continue;
            }
            match self.client.inspect_volume(name).await {
                Ok(existing) => {
                    check_volume_owner(name, &existing.labels, scope, resource)?;
                    continue;
                }
                Err(bollard::errors::Error::DockerResponseServerError {
                    status_code: 404, ..
                }) => {}
                Err(source) => {
                    return Err(RuntimeError::Inspect {
                        id: format!("volume {name}"),
                        source,
                    });
                }
            }
            let mut labels = scope.resource_labels(resource);
            labels.insert(LABEL_MANAGED_VOLUME.to_owned(), "true".to_owned());
            let request = VolumeCreateRequest {
                name: Some(name.clone()),
                labels: Some(labels),
                ..Default::default()
            };
            self.client
                .create_volume(request)
                .await
                .map_err(RuntimeError::Start)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::resources_of_managed_volumes;
    use super::{
        LABEL_PROJECT, LABEL_RESOURCE, PortBinding, build_host_config, ensure_network_ownership,
        is_image_missing, local_image_reference, network_name, owned_volume_resource,
        resolve_arguments, split_image_ref,
    };
    use crate::managed_volume::ManagedVolume;
    use lightshuttle_spec::{Argument, InstanceKey, InstanceScope};
    use std::collections::HashMap;
    use std::path::PathBuf;

    const TEST_ALIAS: &str = "host.docker.internal:172.18.0.1";

    fn volume_labels(resource: &str) -> HashMap<String, String> {
        HashMap::from([(LABEL_RESOURCE.to_owned(), resource.to_owned())])
    }

    fn fork_scope(project: &str, key: &str) -> InstanceScope {
        let key = InstanceKey::parse(key).expect("valid key");
        InstanceScope::keyed(project, key, PathBuf::from("/work/tree"))
    }

    #[test]
    fn each_instance_accepts_its_own_managed_volume() {
        let primary = InstanceScope::primary("shop");
        let fork = fork_scope("shop", "k");

        assert_eq!(
            owned_volume_resource(&primary, "lightshuttle.shop.db.data", &volume_labels("db")),
            Some("db".to_owned())
        );
        assert_eq!(
            owned_volume_resource(&fork, "lightshuttle.shop.k.db.data", &volume_labels("db")),
            Some("db".to_owned())
        );
    }

    #[test]
    fn the_primary_never_accepts_a_volume_of_a_fork() {
        let primary = InstanceScope::primary("shop");

        assert_eq!(
            owned_volume_resource(
                &primary,
                "lightshuttle.shop.k.db.data",
                &volume_labels("db")
            ),
            None
        );
    }

    #[test]
    fn a_fork_never_accepts_a_volume_of_the_primary() {
        let fork = fork_scope("shop", "k");

        assert_eq!(
            owned_volume_resource(&fork, "lightshuttle.shop.db.data", &volume_labels("db")),
            None
        );
    }

    #[test]
    fn a_volume_without_a_resource_label_is_never_accepted() {
        let primary = InstanceScope::primary("shop");

        assert_eq!(
            owned_volume_resource(&primary, "lightshuttle.shop.db.data", &HashMap::new()),
            None
        );
    }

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

    #[test]
    fn remove_options_delete_anonymous_volumes() {
        let options = super::remove_options();
        assert!(options.v, "anonymous volumes must go with the container");
        assert!(options.force);
    }

    #[test]
    fn resources_of_managed_volumes_names_the_owners() {
        let volumes = vec![
            managed("acme", "db"),
            managed("acme", "my_cache"),
            managed("other", "db"),
        ];

        let resources = resources_of_managed_volumes(&InstanceScope::primary("acme"), &volumes);

        assert_eq!(resources, vec!["db", "my_cache"]);
    }

    fn managed(project: &str, resource: &str) -> ManagedVolume {
        ManagedVolume {
            name: lightshuttle_spec::managed_volume_name(project, resource),
            project: project.to_owned(),
            resource: resource.to_owned(),
        }
    }

    #[test]
    fn resources_of_managed_volumes_read_the_resource_label() {
        let volumes = vec![
            managed("my_app", "db"),
            managed("my-app", "cache"),
            ManagedVolume {
                name: "lightshuttle.my-app.a.data".to_owned(),
                project: "my-app".to_owned(),
                resource: "label-wins".to_owned(),
            },
        ];

        assert_eq!(
            resources_of_managed_volumes(&InstanceScope::primary("my_app"), &volumes),
            vec!["db"]
        );
        assert_eq!(
            resources_of_managed_volumes(&InstanceScope::primary("my-app"), &volumes),
            vec!["cache", "label-wins"]
        );
    }

    fn network_for(project: &str) -> String {
        network_of(&InstanceScope::primary(project))
    }

    fn network_of(scope: &InstanceScope) -> String {
        network_name(scope).unwrap_or_else(|error| {
            panic!(
                "`{}` should yield a network name, got {error}",
                scope.effective_name()
            );
        })
    }

    fn fork_of(project: &str, key: &str) -> InstanceScope {
        let key = InstanceKey::parse(key).unwrap_or_else(|error| {
            panic!("`{key}` should be a valid instance key, got {error}");
        });
        InstanceScope::keyed(project, key, PathBuf::from("/work/tree"))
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
            ensure_network_ownership(
                "lightshuttle-shop",
                &InstanceScope::primary("shop"),
                Some(&labels)
            )
            .is_ok(),
            "a network this project created must be reusable"
        );
    }

    #[test]
    fn an_existing_network_owned_by_another_project_is_refused() {
        let labels = labels_owned_by("other");
        let error = ensure_network_ownership(
            "lightshuttle-shop",
            &InstanceScope::primary("shop"),
            Some(&labels),
        )
        .expect_err("a foreign network must not be shared");

        assert!(
            error.to_string().contains("other"),
            "the diagnostic should name the owner, got: {error}"
        );
    }

    #[test]
    fn a_fork_network_is_named_after_the_effective_name() {
        let fork = fork_of("shop", "k");

        let expected = lightshuttle_manifest::DnsName::from_manifest_name("shop.k")
            .unwrap_or_else(|error| panic!("`shop.k` should normalise, got {error}"));
        assert_eq!(
            network_of(&fork),
            format!("lightshuttle-{}", expected.as_str())
        );
        assert_ne!(network_of(&fork), network_for("shop"));
    }

    /// `shop--k` as a primary project and `shop` forked with key `k` must share
    /// no name: not the container, not the network, not the managed volume.
    #[test]
    fn a_project_named_with_double_dash_never_meets_a_fork() {
        let primary = InstanceScope::primary("shop--k");
        let fork = fork_of("shop", "k");

        assert_ne!(network_of(&primary), network_of(&fork));
        assert_ne!(primary.container_name("db"), fork.container_name("db"));
        assert_ne!(
            primary.managed_volume_name("db"),
            fork.managed_volume_name("db")
        );
    }

    #[test]
    fn a_fork_network_owned_by_the_primary_is_refused() {
        let labels = labels_owned_by("shop");
        let error =
            ensure_network_ownership("lightshuttle-shop-k", &fork_of("shop", "k"), Some(&labels))
                .expect_err("a fork must not share the network of the primary");

        assert!(
            error.to_string().contains("`shop`"),
            "the diagnostic should name the owner, got: {error}"
        );
    }

    #[test]
    fn a_primary_network_owned_by_a_fork_is_refused() {
        let labels = labels_owned_by("shop.k");

        let result = ensure_network_ownership(
            "lightshuttle-shop",
            &InstanceScope::primary("shop"),
            Some(&labels),
        );

        assert!(result.is_err(), "the primary must not reuse a fork network");
    }

    #[test]
    fn a_fork_reuses_its_own_network() {
        let labels = labels_owned_by("shop.k");

        let result =
            ensure_network_ownership("lightshuttle-shop-k", &fork_of("shop", "k"), Some(&labels));

        assert!(result.is_ok(), "got {result:?}");
    }

    /// A fork container carries the identity of its instance, the primary
    /// carries exactly what 0.6.1 wrote.
    #[test]
    fn containers_are_labelled_by_instance() {
        let primary = InstanceScope::primary("shop").resource_labels("db");
        assert_eq!(primary.len(), 2);
        assert_eq!(primary.get(LABEL_PROJECT).map(String::as_str), Some("shop"));

        let fork = fork_of("shop", "k").resource_labels("db");
        assert_eq!(fork.get(LABEL_PROJECT).map(String::as_str), Some("shop.k"));
        assert_eq!(
            fork.get("lightshuttle.stack").map(String::as_str),
            Some("shop")
        );
        assert_eq!(
            fork.get("lightshuttle.instance").map(String::as_str),
            Some("k")
        );
    }

    /// A network created by hand, or by a version that predates the label,
    /// carries no ownership marker. Attaching to it silently would put the
    /// project on a network nobody owns.
    #[test]
    fn an_existing_unlabelled_network_is_refused() {
        assert!(
            ensure_network_ownership("lightshuttle-shop", &InstanceScope::primary("shop"), None)
                .is_err()
        );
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
        let config = build_host_config(ports, &[], TEST_ALIAS);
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
        let config = build_host_config(&ports, &[], TEST_ALIAS);
        assert_eq!(
            config.extra_hosts.as_deref(),
            Some([TEST_ALIAS.to_owned()].as_slice())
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
        let config = build_host_config(&[], &[], TEST_ALIAS);
        assert_eq!(
            config.extra_hosts.as_deref(),
            Some([TEST_ALIAS.to_owned()].as_slice())
        );
    }

    fn network_with_gateway(gateway: Option<&str>) -> bollard::models::NetworkInspect {
        bollard::models::NetworkInspect {
            ipam: Some(bollard::models::Ipam {
                config: Some(vec![bollard::models::IpamConfig {
                    gateway: gateway.map(str::to_owned),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn server_error(status_code: u16) -> bollard::errors::Error {
        bollard::errors::Error::DockerResponseServerError {
            status_code,
            message: "test".to_owned(),
        }
    }

    #[test]
    fn an_existing_network_reports_its_gateway() {
        let probe = super::probe_project_network(Ok(network_with_gateway(Some("172.18.0.1"))))
            .expect("an existing network is probed");
        assert_eq!(probe, (Some("172.18.0.1".parse().expect("valid")), true));
    }

    #[test]
    fn an_existing_network_without_gateway_is_still_present() {
        let probe = super::probe_project_network(Ok(network_with_gateway(None)))
            .expect("an existing network is probed");
        assert_eq!(probe, (None, true));
    }

    #[test]
    fn a_missing_network_is_absent_not_an_error() {
        let probe = super::probe_project_network(Err(server_error(404)))
            .expect("a 404 means the network does not exist yet");
        assert_eq!(probe, (None, false));
    }

    #[test]
    fn any_other_daemon_failure_is_propagated() {
        assert!(super::probe_project_network(Err(server_error(500))).is_err());
    }

    #[test]
    fn docker_desktop_is_recognised_by_the_operating_system_label() {
        assert!(super::is_docker_desktop(Some("Docker Desktop")));
        assert!(!super::is_docker_desktop(Some("Ubuntu 24.04 LTS")));
        assert!(!super::is_docker_desktop(None));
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
}
