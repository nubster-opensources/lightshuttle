//! A process that declares a port and also sets `PORT` itself.
//!
//! The fork hands the reserved port to the process through `PORT`. A `PORT`
//! of the manifest author would bypass that reservation, and the process would
//! listen on the port the primary instance may be using, so a fork refuses it
//! at lowering. The primary keeps the environment exactly as declared.

use lightshuttle_manifest::{Manifest, ResourceKind};
use lightshuttle_spec::{
    InstanceKey, InstanceScope, ResourceSpec, SpecError, declared_host_ports, lower_spec,
};

fn fork() -> InstanceScope {
    let key = InstanceKey::parse("k").expect("valid key");
    InstanceScope::keyed("shop", key, std::path::PathBuf::from("/w"))
}

fn resource(yaml: &str, name: &str) -> ResourceKind {
    Manifest::parse(yaml)
        .expect("manifest parses")
        .resources
        .swap_remove(name)
        .expect("resource declared")
}

const PORT_AND_PORT_VARIABLE: &str = r#"
project:
  name: shop
resources:
  web:
    process:
      command: ["node", "web.js"]
      port: 3000
      env:
        PORT: "7777"
"#;

const PORT_VARIABLE_WITHOUT_PORT: &str = r#"
project:
  name: shop
resources:
  worker:
    process:
      command: ["node", "worker.js"]
      env:
        PORT: "7777"
"#;

#[test]
fn the_primary_keeps_a_declared_port_variable() {
    let kind = resource(PORT_AND_PORT_VARIABLE, "web");

    let spec = lower_spec(&InstanceScope::primary("shop"), "web", &kind).expect("primary lowers");

    let ResourceSpec::Process(process) = spec else {
        panic!("a process lowers to a process spec");
    };
    assert_eq!(process.env["PORT"], "7777");
    assert_eq!(process.port, Some(3000));
}

#[test]
fn a_fork_refuses_a_declared_port_variable_naming_the_resource() {
    let kind = resource(PORT_AND_PORT_VARIABLE, "web");

    let error = lower_spec(&fork(), "web", &kind).expect_err("the fork refuses it");

    match &error {
        SpecError::PortVariableInFork { resource } => assert_eq!(resource, "web"),
        other => panic!("expected PortVariableInFork, got {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains("web"), "{message}");
    assert!(message.contains("PORT"), "{message}");
}

#[test]
fn a_fork_process_without_a_declared_port_may_set_port_freely() {
    let kind = resource(PORT_VARIABLE_WITHOUT_PORT, "worker");

    let spec = lower_spec(&fork(), "worker", &kind).expect("nothing is reserved for it");

    let ResourceSpec::Process(process) = spec else {
        panic!("a process lowers to a process spec");
    };
    assert_eq!(process.env["PORT"], "7777");
}

const DECLARED_EVERYWHERE: &str = r#"
project:
  name: shop
resources:
  db:
    postgres:
      version: "16"
      port: 50000
  cache:
    redis:
      version: "7"
  api:
    container:
      image: alpine
      ports: ["50100:80", 8081]
  web:
    process:
      command: ["node", "web.js"]
      port: 3000
  worker:
    process:
      command: ["node", "worker.js"]
"#;

#[test]
fn every_host_port_declared_in_the_manifest_is_listed() {
    let manifest = Manifest::parse(DECLARED_EVERYWHERE).expect("manifest parses");

    let mut ports: Vec<u16> = manifest
        .resources
        .values()
        .flat_map(declared_host_ports)
        .collect();
    ports.sort_unstable();

    assert_eq!(ports, vec![3000, 6379, 8081, 50000, 50100]);
}
