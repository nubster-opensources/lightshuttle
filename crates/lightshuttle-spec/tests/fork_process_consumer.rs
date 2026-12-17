//! What a native process of a fork is told about the ports of its
//! dependencies.
//!
//! The declared host port of a dependency belongs to the primary instance. A
//! fork publishes on a port the daemon chose, so a process of the fork that
//! was handed the declared one would connect to the primary's database
//! without a single error to show for it.

use lightshuttle_manifest::{Manifest, ResourceKind};
use lightshuttle_spec::{
    ConsumerKind, InstanceKey, InstanceScope, PortBinding, PortScheme, SpecError,
    outputs_for_consumer, outputs_for_consumer_with_published,
};

fn fork() -> InstanceScope {
    let key = InstanceKey::parse("k").expect("valid key");
    InstanceScope::keyed("shop", key, std::path::PathBuf::from("/w"))
}

fn as_process() -> ConsumerKind {
    ConsumerKind::Process {
        process_address: "127.0.0.1".parse().expect("valid address literal"),
    }
}

fn resource(yaml: &str, name: &str) -> ResourceKind {
    Manifest::parse(yaml)
        .expect("manifest parses")
        .resources
        .swap_remove(name)
        .expect("resource declared")
}

fn binding(container_port: u16, host_port: u16) -> PortBinding {
    PortBinding::new(container_port, None, host_port, PortScheme::Tcp)
}

const POSTGRES_ON_5432: &str = r"
project:
  name: shop
resources:
  db:
    postgres:
      version: '16'
      password: secret
      port: 5432
";

#[test]
fn a_fork_process_gets_the_published_port_of_a_postgres() {
    let kind = resource(POSTGRES_ON_5432, "db");

    let outputs = outputs_for_consumer_with_published(
        &fork(),
        "db",
        &kind,
        as_process(),
        &[binding(5432, 49153)],
    )
    .expect("outputs render");

    assert_eq!(outputs["port"], "49153");
    assert_eq!(outputs["host"], "127.0.0.1");
    assert!(
        outputs["url"].contains("127.0.0.1:49153"),
        "{}",
        outputs["url"]
    );
    assert!(!outputs.values().any(|value| value.contains("5432")));
}

#[test]
fn a_fork_process_never_falls_back_to_the_declared_port() {
    let kind = resource(POSTGRES_ON_5432, "db");

    let error = outputs_for_consumer(&fork(), "db", &kind, as_process())
        .expect_err("a fork has no host port to give before the daemon chose one");

    assert!(matches!(error, SpecError::NoPublishedPort { .. }));
}

#[test]
fn a_zero_port_is_not_a_published_port() {
    let kind = resource(POSTGRES_ON_5432, "db");

    let error = outputs_for_consumer_with_published(
        &fork(),
        "db",
        &kind,
        as_process(),
        &[binding(5432, 0)],
    )
    .expect_err("zero names nothing");

    assert!(matches!(error, SpecError::NoPublishedPort { .. }));
}

#[test]
fn the_primary_keeps_the_declared_port_whatever_is_passed() {
    let kind = resource(POSTGRES_ON_5432, "db");

    let outputs = outputs_for_consumer_with_published(
        &InstanceScope::primary("shop"),
        "db",
        &kind,
        as_process(),
        &[],
    )
    .expect("outputs render");

    assert_eq!(outputs["port"], "5432");
}

#[test]
fn a_fork_process_gets_the_published_ports_of_a_container() {
    let kind = resource(
        r"
project:
  name: shop
resources:
  web:
    container:
      image: alpine
      ports: ['8080:80', '9090:90']
",
        "web",
    );

    let outputs = outputs_for_consumer_with_published(
        &fork(),
        "web",
        &kind,
        as_process(),
        &[binding(80, 50001), binding(90, 50002)],
    )
    .expect("outputs render");

    assert_eq!(outputs["port"], "50001");
    assert_eq!(outputs["ports"], "50001,50002");
}

#[test]
fn a_fork_container_consumer_still_sees_container_ports() {
    let kind = resource(POSTGRES_ON_5432, "db");

    let outputs = outputs_for_consumer_with_published(
        &fork(),
        "db",
        &kind,
        ConsumerKind::Container,
        &[binding(5432, 49153)],
    )
    .expect("outputs render");

    assert_eq!(outputs["port"], "5432");
    assert_eq!(outputs["host"], "db");
}
