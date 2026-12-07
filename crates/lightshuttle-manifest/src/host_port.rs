//! Stable host port allocation for managed resources.

use crate::model::Manifest;

/// Gives every `postgres` or `redis` resource without a `port` the first free
/// host port from its default (5432 or 6379), walking `resources` in
/// declaration order.
///
/// A port is free when no other resource declares it explicitly (managed
/// resource `port`, container or dockerfile host port, process `port`, the
/// effective dashboard port) and no earlier resource was already given it.
#[allow(dead_code)]
pub(crate) fn assign_host_ports(manifest: &mut Manifest) {
    let _ = manifest;
    unimplemented!("host-ports")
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
