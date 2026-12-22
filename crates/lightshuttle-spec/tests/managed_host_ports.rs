//! A managed resource listens on its fixed port inside the container and
//! publishes the manifest `port` on the host. Consumers see the address that
//! is reachable from where they run: the container port from another
//! container, the published host port from a native process.

use lightshuttle_manifest::Manifest;
use lightshuttle_spec::InstanceScope;
use lightshuttle_spec::{ConsumerKind, ResourceOutputs, from_resource, outputs_for_consumer};

const POSTGRES_CONTAINER_PORT: u16 = 5432;
const REDIS_CONTAINER_PORT: u16 = 6379;

fn manifest(yaml: &str) -> Manifest {
    Manifest::parse(yaml).expect("manifest parses")
}

fn published_ports(manifest: &Manifest, resource: &str) -> Vec<(u16, u16)> {
    let kind = manifest
        .resources
        .get(resource)
        .unwrap_or_else(|| panic!("resource `{resource}` is missing"));
    let resolved = from_resource(
        &InstanceScope::primary(&manifest.project.name),
        resource,
        kind,
    )
    .expect("resolution succeeds");
    resolved
        .spec
        .as_container()
        .expect("a managed resource is a container")
        .ports
        .iter()
        .map(|binding| (binding.host_port, binding.container_port))
        .collect()
}

fn outputs(manifest: &Manifest, resource: &str, consumer: ConsumerKind) -> ResourceOutputs {
    let kind = manifest
        .resources
        .get(resource)
        .unwrap_or_else(|| panic!("resource `{resource}` is missing"));
    outputs_for_consumer(
        &InstanceScope::primary(&manifest.project.name),
        resource,
        kind,
        consumer,
    )
    .expect("outputs render")
}

fn as_process() -> ConsumerKind {
    ConsumerKind::Process {
        process_address: "127.0.0.1".parse().expect("valid address literal"),
    }
}

const POSTGRES_ON_5433: &str = r"
project:
  name: shop
resources:
  db:
    postgres:
      version: '16'
      password: secret
      port: 5433
";

const REDIS_ON_6380: &str = r"
project:
  name: shop
resources:
  cache:
    redis:
      version: '7'
      password: secret
      port: 6380
";

#[test]
fn a_postgres_with_a_port_publishes_it_on_the_host_and_listens_on_5432() {
    let manifest = manifest(POSTGRES_ON_5433);
    assert_eq!(
        published_ports(&manifest, "db"),
        vec![(5433, POSTGRES_CONTAINER_PORT)]
    );
}

#[test]
fn a_redis_with_a_port_publishes_it_on_the_host_and_listens_on_6379() {
    let manifest = manifest(REDIS_ON_6380);
    assert_eq!(
        published_ports(&manifest, "cache"),
        vec![(6380, REDIS_CONTAINER_PORT)]
    );
}

#[test]
fn the_second_postgres_without_a_port_publishes_5433_toward_5432() {
    let manifest = manifest(
        r"
project:
  name: shop
resources:
  first:
    postgres:
      version: '16'
      password: secret
  second:
    postgres:
      version: '16'
      password: secret
",
    );
    assert_eq!(published_ports(&manifest, "first"), vec![(5432, 5432)]);
    assert_eq!(published_ports(&manifest, "second"), vec![(5433, 5432)]);
}

#[test]
fn the_second_redis_without_a_port_publishes_6380_toward_6379() {
    let manifest = manifest(
        r"
project:
  name: shop
resources:
  first:
    redis:
      version: '7'
      password: secret
  second:
    redis:
      version: '7'
      password: secret
",
    );
    assert_eq!(published_ports(&manifest, "first"), vec![(6379, 6379)]);
    assert_eq!(published_ports(&manifest, "second"), vec![(6380, 6379)]);
}

#[test]
fn a_container_consumer_gets_the_postgres_container_port() {
    let manifest = manifest(POSTGRES_ON_5433);
    let outputs = outputs(&manifest, "db", ConsumerKind::Container);
    assert_eq!(outputs.get("port").map(String::as_str), Some("5432"));
    let host = outputs.get("host").expect("host output");
    let url = outputs.get("url").expect("url output");
    assert!(
        url.contains(&format!("@{host}:5432/")),
        "the url must target the container port on the container host, got: {url}"
    );
}

#[test]
fn a_process_consumer_gets_the_postgres_host_port() {
    let manifest = manifest(POSTGRES_ON_5433);
    let outputs = outputs(&manifest, "db", as_process());
    assert_eq!(outputs.get("port").map(String::as_str), Some("5433"));
    assert_eq!(outputs.get("host").map(String::as_str), Some("127.0.0.1"));
    let url = outputs.get("url").expect("url output");
    assert!(
        url.contains("@127.0.0.1:5433/"),
        "the url must target the published port on loopback, got: {url}"
    );
}

#[test]
fn a_container_consumer_gets_the_redis_container_port() {
    let manifest = manifest(REDIS_ON_6380);
    let outputs = outputs(&manifest, "cache", ConsumerKind::Container);
    assert_eq!(outputs.get("port").map(String::as_str), Some("6379"));
    let host = outputs.get("host").expect("host output");
    let url = outputs.get("url").expect("url output");
    assert!(
        url.contains(&format!("@{host}:6379")),
        "the url must target the container port on the container host, got: {url}"
    );
}

#[test]
fn a_process_consumer_gets_the_redis_host_port() {
    let manifest = manifest(REDIS_ON_6380);
    let outputs = outputs(&manifest, "cache", as_process());
    assert_eq!(outputs.get("port").map(String::as_str), Some("6380"));
    assert_eq!(outputs.get("host").map(String::as_str), Some("127.0.0.1"));
    let url = outputs.get("url").expect("url output");
    assert!(
        url.contains("@127.0.0.1:6380"),
        "the url must target the published port on loopback, got: {url}"
    );
}
