//! Rendering a resource's outputs from the point of view of what consumes them.

use std::net::IpAddr;

use lightshuttle_manifest::ResourceKind;

use crate::error::{Result, SpecError};
use crate::instance::InstanceScope;
use crate::spec::{
    PortBinding, ResourceOutputs, from_resource, from_resource_for_native_process,
    from_resource_on_host,
};

/// Hostname through which a container reaches the machine hosting it, and
/// therefore the native processes running there.
///
/// Docker Desktop resolves it on its own; on a bare Linux engine the runtime
/// makes it resolvable by setting `host.docker.internal:host-gateway` on every
/// container it starts.
pub const HOST_GATEWAY_NAME: &str = "host.docker.internal";

/// Address through which a native process reaches a resource published on
/// the host: a managed resource or a container's published port.
///
/// Always the loopback, never `0.0.0.0`. Measured on 2026-09-18 and recorded
/// in `docs/design/process-networking.md`: published ports are bound to the
/// loopback so a development service is not exposed to the local network.
/// Another native process is not reached here but at the address the runtime
/// bound it to, carried by [`ConsumerKind::Process`].
pub const LOOPBACK_ADDRESS: &str = "127.0.0.1";

/// What kind of resource is reading a `${resources.<name>.<property>}`
/// reference.
///
/// Introduced because a reference stops having one value. A container and a
/// native process do not reach the same service by the same address, so the
/// same reference in the same manifest renders differently depending on which
/// side asks. That is a real loss of simplicity, accepted deliberately: the
/// alternative was to publish development services on the local network, or
/// to make one of the two sides unable to reach the other at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumerKind {
    /// A container attached to the project network.
    Container,
    /// A process running natively on the developer's machine.
    Process {
        /// Address the runtime binds every native process of the project to,
        /// as answered by `ResourceRuntime::process_bind_address`.
        ///
        /// Carried here because this crate stays pure: it never asks the
        /// runtime, the caller does, once per start. It is the host rendered
        /// for another process of the project, the only address that process
        /// listens on.
        process_address: IpAddr,
    },
}

/// Outputs of `resource_name` as `consumer` would see them.
///
/// The four cases, which are the network design of #171 made executable:
///
/// | Consumer | Target | Host rendered |
/// |---|---|---|
/// | container | container | the resource name, resolved by the bridge DNS |
/// | container | process | `host.docker.internal` |
/// | process | container | `127.0.0.1` and the port published on the host |
/// | process | process | the project's process bind address and the process port |
/// | process | managed resource | `127.0.0.1` and the published port |
///
/// Note what this is not: [`crate::from_resource_on_host`] answers a
/// different question, the hostname a *deployment target* reaches a service
/// through, and belongs to the export pipeline. Local execution and export
/// must not share one notion of "host": they disagree on every line above.
///
/// # Errors
///
/// Returns a [`crate::SpecError`] when the declaration is structurally
/// invalid, or when a process asks for a container publishing no port.
///
/// A target `process` declaring no `port` is not an error here: it renders no
/// address outputs, so a bare `depends_on` on it succeeds. A reference to one
/// of its address properties is refused earlier, by manifest validation, and
/// failing that by the interpolation of an unknown property.
pub fn outputs_for_consumer(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
    consumer: ConsumerKind,
) -> Result<ResourceOutputs> {
    outputs_for_consumer_with_published(scope, resource_name, kind, consumer, &[])
}

/// Outputs of `resource_name` as `consumer` would see them, with the host
/// ports the daemon really bound.
///
/// `published` holds the bindings of the dependency after its start, each with
/// the host port read back. It matters to a native process reaching a managed
/// resource or a container, and only in an instance that remaps host ports
/// (a fork): there the declared host port belongs to the primary instance, so
/// it is never rendered. A binding missing from `published`, or published on
/// `0`, is an error rather than a fallback. The same holds for a `process`
/// declaring a port: its binding carries the declared port as the container
/// port and the port reserved for the fork as the host port. In the primary
/// instance the declared ports are the real ones and `published` is not read.
///
/// # Errors
///
/// The errors of [`outputs_for_consumer`], and [`crate::SpecError::NoPublishedPort`]
/// when a process asks a fork's resource for a host port that was not
/// published.
pub fn outputs_for_consumer_with_published(
    scope: &InstanceScope,
    resource_name: &str,
    kind: &ResourceKind,
    consumer: ConsumerKind,
    published: &[PortBinding],
) -> Result<ResourceOutputs> {
    // Matched on the kind first, and exhaustively, so that a fifth resource
    // kind makes the compiler list this table among the places that must
    // decide what address it exposes.
    match kind {
        ResourceKind::Process(config) => {
            let host = match consumer {
                ConsumerKind::Container => HOST_GATEWAY_NAME.to_owned(),
                ConsumerKind::Process { process_address } => process_address.to_string(),
            };
            // In a fork the declared port of a process belongs to the primary
            // instance: its own is the one reserved before the start, and a
            // consumer that was handed the declared one would connect to the
            // primary. Fail closed, for a process and a container alike.
            let port = match config
                .port
                .as_ref()
                .map(lightshuttle_manifest::ProcessPort::number)
            {
                Some(declared) if scope.remaps_host_ports() => {
                    Some(published_host_port(resource_name, declared, published)?)
                }
                other => other,
            };
            Ok(process_outputs(&host, port))
        }

        // A managed resource listens on a fixed port inside its container and
        // publishes the manifest `port` on the host. A container reaches it on
        // the container port through the bridge DNS; a native process is not on
        // the project network, so it gets the loopback address and the host
        // port. `host`, `port` and `url` all follow that choice.
        ResourceKind::Postgres(_) | ResourceKind::Redis(_) => match consumer {
            ConsumerKind::Container => Ok(from_resource(scope, resource_name, kind)?.outputs),
            ConsumerKind::Process { .. } => {
                let published_port = if scope.remaps_host_ports() {
                    let container_port = from_resource(scope, resource_name, kind)?
                        .spec
                        .as_container()
                        .and_then(|spec| spec.ports.first().map(|port| port.container_port))
                        .ok_or_else(|| no_published_port(resource_name))?;
                    Some(published_host_port(
                        resource_name,
                        container_port,
                        published,
                    )?)
                } else {
                    None
                };
                Ok(from_resource_for_native_process(
                    scope,
                    resource_name,
                    kind,
                    LOOPBACK_ADDRESS,
                    published_port,
                )?
                .outputs)
            }
        },

        // A container's own `ports` output holds *container* ports, which a
        // native process cannot reach: it is not on the project network. The
        // published host ports replace them, and a container publishing none
        // is refused rather than rendered as an address that resolves to
        // nothing.
        ResourceKind::Container(_) | ResourceKind::Dockerfile(_) => match consumer {
            ConsumerKind::Container => Ok(from_resource(scope, resource_name, kind)?.outputs),
            ConsumerKind::Process { .. } => {
                let resolved = from_resource_on_host(scope, resource_name, kind, LOOPBACK_ADDRESS)?;
                let host_ports: Vec<u16> = match resolved.spec.as_container() {
                    Some(spec) if scope.remaps_host_ports() => spec
                        .ports
                        .iter()
                        .map(|port| {
                            published_host_port(resource_name, port.container_port, published)
                        })
                        .collect::<Result<_>>()?,
                    Some(spec) => spec.ports.iter().map(|port| port.host_port).collect(),
                    None => Vec::new(),
                };
                let Some(first) = host_ports.first() else {
                    return Err(SpecError::NoPublishedPort {
                        resource: resource_name.to_owned(),
                    });
                };
                let mut outputs = resolved.outputs;
                outputs.insert("port".to_owned(), first.to_string());
                outputs.insert(
                    "ports".to_owned(),
                    host_ports
                        .iter()
                        .map(u16::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                );
                Ok(outputs)
            }
        },
    }
}

/// Host port the daemon bound for `container_port`, as read back after the
/// start. Never `0`, never the declared port.
fn published_host_port(
    resource_name: &str,
    container_port: u16,
    published: &[PortBinding],
) -> Result<u16> {
    published
        .iter()
        .find(|binding| binding.container_port == container_port && binding.host_port != 0)
        .map(|binding| binding.host_port)
        .ok_or_else(|| no_published_port(resource_name))
}

fn no_published_port(resource_name: &str) -> SpecError {
    SpecError::NoPublishedPort {
        resource: resource_name.to_owned(),
    }
}

/// Outputs of a `process` resource seen from `host`.
///
/// No `url` output, deliberately. A process declares a port, never a
/// protocol: rendering `http://` would be a guess, and a guess that lands in
/// an environment variable is discovered by the service that reads it, not by
/// the developer who wrote the manifest. A `${resources.<name>.url}` reference
/// to a process is refused as an unknown property instead.
///
/// A process declaring no port has no address, so it renders no outputs at
/// all (no `host` either: a host alone names nothing reachable). That is not a
/// failure, because a companion listening on nothing is waited for through
/// `depends_on` like any other resource.
pub(crate) fn process_outputs(host: &str, port: Option<u16>) -> ResourceOutputs {
    let mut outputs = ResourceOutputs::new();
    if let Some(port) = port {
        outputs.insert("host".to_owned(), host.to_owned());
        outputs.insert("port".to_owned(), port.to_string());
    }
    outputs
}
