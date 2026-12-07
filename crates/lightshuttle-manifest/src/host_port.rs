//! Stable host port allocation for managed resources.

use std::collections::HashSet;

use crate::model::{Manifest, PortMapping, PortTarget, ResourceKind};

/// Name under which the dashboard appears in host port conflicts.
pub(crate) const DASHBOARD_OWNER: &str = "dashboard";

const POSTGRES_DEFAULT_PORT: u16 = 5432;
const REDIS_DEFAULT_PORT: u16 = 6379;

/// Every host port declared explicitly, in declaration order, with the name
/// of the resource that declares it.
///
/// Resources come first in the order of `resources`, the dashboard last. The
/// dashboard is only listed when it declares a port: without one it takes a
/// random free port at startup, which cannot collide by construction.
pub(crate) fn declared_host_ports(manifest: &Manifest) -> Vec<(u16, &str)> {
    let mut declared = Vec::new();
    for (name, kind) in &manifest.resources {
        match kind {
            ResourceKind::Postgres(config) => {
                declared.extend(config.port.map(|port| (port, name.as_str())));
            }
            ResourceKind::Redis(config) => {
                declared.extend(config.port.map(|port| (port, name.as_str())));
            }
            ResourceKind::Container(config) => declared.extend(
                config
                    .ports
                    .iter()
                    .filter_map(mapping_host_port)
                    .map(|port| (port, name.as_str())),
            ),
            ResourceKind::Dockerfile(config) => declared.extend(
                config
                    .ports
                    .iter()
                    .filter_map(mapping_host_port)
                    .map(|port| (port, name.as_str())),
            ),
            ResourceKind::Process(config) => {
                declared.extend(config.port.map(|port| (port.number(), name.as_str())));
            }
        }
    }
    if let Some(port) = manifest
        .dashboard
        .as_ref()
        .and_then(|dashboard| dashboard.port)
    {
        declared.push((port, DASHBOARD_OWNER));
    }
    declared
}

/// The host port a `ports` entry publishes, or `None` when the entry is not
/// readable (the spec resolution reports such an entry with its own error).
fn mapping_host_port(mapping: &PortMapping) -> Option<u16> {
    match mapping {
        PortMapping::Container(port) => Some(*port),
        PortMapping::Mapping(text) => host_port_of_text(text),
        PortMapping::Detailed(detailed) => match &detailed.mapping {
            PortTarget::Container(port) => Some(*port),
            PortTarget::Mapping(text) => host_port_of_text(text),
        },
    }
}

/// Reads the host port out of `host:container`, `address:host:container` or
/// `[address]:host:container`.
fn host_port_of_text(text: &str) -> Option<u16> {
    let ports = match text.strip_prefix('[') {
        Some(rest) => rest.split_once("]:")?.1,
        None => match text.split(':').count() {
            2 => text,
            3 => text.split_once(':')?.1,
            _ => return None,
        },
    };
    ports.split_once(':')?.0.parse().ok()
}

/// Gives every `postgres` or `redis` resource without a `port` the first free
/// host port from its default (5432 or 6379), walking `resources` in
/// declaration order.
///
/// A port is free when no other resource declares it explicitly (managed
/// resource `port`, container or dockerfile host port, process `port`, the
/// dashboard port when it is declared) and no earlier resource was already
/// given it. The dashboard is always skipped when it declares a port, whether
/// or not it ends up serving: the manifest has no switch to turn it off.
pub(crate) fn assign_host_ports(manifest: &mut Manifest) {
    let mut taken: HashSet<u16> = declared_host_ports(manifest)
        .into_iter()
        .map(|(port, _)| port)
        .collect();
    for kind in manifest.resources.values_mut() {
        let (slot, default) = match kind {
            ResourceKind::Postgres(config) => (&mut config.port, POSTGRES_DEFAULT_PORT),
            ResourceKind::Redis(config) => (&mut config.port, REDIS_DEFAULT_PORT),
            _ => continue,
        };
        if slot.is_some() {
            continue;
        }
        let free = (default..=u16::MAX).find(|candidate| !taken.contains(candidate));
        if let Some(port) = free {
            taken.insert(port);
            *slot = Some(port);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::assign_host_ports;
    use crate::model::{Manifest, ResourceKind};

    fn parse_unassigned(yaml: &str) -> Manifest {
        serde_norway::from_str(yaml).expect("yaml deserializes without validation")
    }

    fn postgres_port(manifest: &Manifest, name: &str) -> Option<u16> {
        match manifest.resources.get(name) {
            Some(ResourceKind::Postgres(config)) => config.port,
            other => panic!("`{name}` is not a postgres resource: {other:?}"),
        }
    }

    fn redis_port(manifest: &Manifest, name: &str) -> Option<u16> {
        match manifest.resources.get(name) {
            Some(ResourceKind::Redis(config)) => config.port,
            other => panic!("`{name}` is not a redis resource: {other:?}"),
        }
    }

    #[test]
    fn two_postgres_without_port_get_5432_then_5433() {
        let mut manifest = parse_unassigned(
            r"
project:
  name: app
resources:
  first:
    postgres:
      version: '16'
  second:
    postgres:
      version: '16'
",
        );
        assign_host_ports(&mut manifest);
        assert_eq!(postgres_port(&manifest, "first"), Some(5432));
        assert_eq!(postgres_port(&manifest, "second"), Some(5433));
    }

    #[test]
    fn two_redis_without_port_get_6379_then_6380() {
        let mut manifest = parse_unassigned(
            r"
project:
  name: app
resources:
  first:
    redis:
      version: '7'
  second:
    redis:
      version: '7'
",
        );
        assign_host_ports(&mut manifest);
        assert_eq!(redis_port(&manifest, "first"), Some(6379));
        assert_eq!(redis_port(&manifest, "second"), Some(6380));
    }

    #[test]
    fn an_explicit_port_is_left_untouched() {
        let mut manifest = parse_unassigned(
            r"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
      port: 5440
",
        );
        assign_host_ports(&mut manifest);
        assert_eq!(postgres_port(&manifest, "db"), Some(5440));
    }

    #[test]
    fn a_postgres_skips_a_port_declared_explicitly_further_down() {
        let mut manifest = parse_unassigned(
            r"
project:
  name: app
resources:
  first:
    postgres:
      version: '16'
  second:
    postgres:
      version: '16'
      port: 5432
",
        );
        assign_host_ports(&mut manifest);
        assert_eq!(postgres_port(&manifest, "second"), Some(5432));
        assert_eq!(postgres_port(&manifest, "first"), Some(5433));
    }
}
