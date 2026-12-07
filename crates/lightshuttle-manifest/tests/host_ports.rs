//! Host port allocation and conflict detection for managed resources: every
//! `postgres` and `redis` ends up with a stable, distinct host port after
//! parsing, and two explicit declarations of the same port are refused.

use lightshuttle_manifest::{Manifest, ManifestError, ResourceKind};

fn parse(yaml: &str) -> Manifest {
    Manifest::parse(yaml).expect("manifest parses")
}

fn port_of(manifest: &Manifest, name: &str) -> Option<u16> {
    match manifest.resources.get(name) {
        Some(ResourceKind::Postgres(config)) => config.port,
        Some(ResourceKind::Redis(config)) => config.port,
        other => panic!("`{name}` is not a managed resource: {other:?}"),
    }
}

fn duplicate(yaml: &str) -> ManifestError {
    Manifest::parse(yaml).expect_err("a duplicated host port must be refused")
}

#[test]
fn two_postgres_without_port_get_5432_then_5433() {
    let manifest = parse(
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
    assert_eq!(port_of(&manifest, "first"), Some(5432));
    assert_eq!(port_of(&manifest, "second"), Some(5433));
}

#[test]
fn two_redis_without_port_get_6379_then_6380() {
    let manifest = parse(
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
    assert_eq!(port_of(&manifest, "first"), Some(6379));
    assert_eq!(port_of(&manifest, "second"), Some(6380));
}

#[test]
fn a_resource_added_at_the_end_does_not_move_the_others() {
    let before = parse(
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
    let after = parse(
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
  third:
    postgres:
      version: '16'
",
    );
    assert_eq!(port_of(&after, "first"), port_of(&before, "first"));
    assert_eq!(port_of(&after, "second"), port_of(&before, "second"));
    assert_eq!(port_of(&after, "third"), Some(5434));
}

#[test]
fn a_postgres_skips_a_port_declared_explicitly_further_down() {
    let manifest = parse(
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
    assert_eq!(port_of(&manifest, "second"), Some(5432));
    assert_eq!(port_of(&manifest, "first"), Some(5433));
}

#[test]
fn a_postgres_skips_a_host_port_published_by_a_container() {
    let manifest = parse(
        r"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
  web:
    container:
      image: alpine
      ports:
        - '5432:80'
",
    );
    assert_eq!(port_of(&manifest, "db"), Some(5433));
}

#[test]
fn a_redis_skips_the_port_of_a_process() {
    let manifest = parse(
        r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
  worker:
    process:
      command: ['node', 'server.js']
      port: 6379
",
    );
    assert_eq!(port_of(&manifest, "cache"), Some(6380));
}

#[test]
fn a_postgres_skips_the_effective_dashboard_port() {
    let manifest = parse(
        r"
project:
  name: app
dashboard:
  port: 5432
resources:
  db:
    postgres:
      version: '16'
",
    );
    assert_eq!(port_of(&manifest, "db"), Some(5433));
}

#[test]
fn two_postgres_declaring_the_same_port_are_refused() {
    let err = duplicate(
        r"
project:
  name: app
resources:
  first:
    postgres:
      version: '16'
      port: 5432
  second:
    postgres:
      version: '16'
      port: 5432
",
    );
    match err {
        ManifestError::DuplicateHostPort {
            port,
            first,
            second,
        } => {
            assert_eq!(port, 5432);
            assert_eq!(first, "first");
            assert_eq!(second, "second");
        }
        other => panic!("expected DuplicateHostPort, got {other:?}"),
    }
}

#[test]
fn a_postgres_and_a_container_publishing_the_same_port_are_refused() {
    let err = duplicate(
        r"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
      port: 5432
  web:
    container:
      image: alpine
      ports:
        - '5432:80'
",
    );
    let message = err.to_string();
    assert!(matches!(err, ManifestError::DuplicateHostPort { .. }));
    assert!(
        message.contains("`db`") && message.contains("`web`") && message.contains("5432"),
        "the message must name both resources and the port, got: {message}"
    );
}

#[test]
fn a_redis_and_a_process_declaring_the_same_port_are_refused() {
    let err = duplicate(
        r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
      port: 6379
  worker:
    process:
      command: ['node', 'server.js']
      port: 6379
",
    );
    let message = err.to_string();
    assert!(matches!(err, ManifestError::DuplicateHostPort { .. }));
    assert!(
        message.contains("`cache`") && message.contains("`worker`") && message.contains("6379"),
        "the message must name both resources and the port, got: {message}"
    );
}

#[test]
fn a_postgres_and_the_dashboard_declaring_the_same_port_are_refused() {
    let err = duplicate(
        r"
project:
  name: app
dashboard:
  port: 5432
resources:
  db:
    postgres:
      version: '16'
      port: 5432
",
    );
    let message = err.to_string();
    assert!(matches!(err, ManifestError::DuplicateHostPort { .. }));
    assert!(
        message.contains("`db`") && message.contains("dashboard") && message.contains("5432"),
        "the message must name the resource and the dashboard, got: {message}"
    );
}
