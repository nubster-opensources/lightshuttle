//! A fork publishes its ports on ones the daemon chose, and the runtime reads
//! them back after the start.
//!
//! Run with `cargo test -p lightshuttle-runtime --test published_ports --
//! --ignored` on a machine where `docker info` succeeds.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{
    DockerRuntime, InstanceKey, InstanceScope, ResourceRuntime, from_resource,
};

mod common;

use common::unique_project;

const REDIS_CONTAINER_PORT: u16 = 6379;

fn docker(arguments: &[&str]) {
    let _ = Command::new("docker")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_fork_redis_publishes_a_free_port_read_back_as_it_is() {
    let project = unique_project("pubports");
    let key = InstanceKey::parse("k").expect("valid key");
    let scope = InstanceScope::keyed(&project, key, PathBuf::from("/w"));
    let yaml = format!(
        "project:\n  name: {project}\nresources:\n  cache:\n    redis:\n      version: '7'\n      port: {REDIS_CONTAINER_PORT}\n"
    );
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let kind = manifest.resources.get("cache").expect("cache exists");
    let resolved = from_resource(&scope, "cache", kind).expect("spec resolves");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");

    let id = runtime.start(&resolved.spec).await.expect("fork starts");
    let published = runtime.published_ports(&id).await;
    let inspected = Command::new("docker")
        .args([
            "port",
            &scope.container_name("cache"),
            &format!("{REDIS_CONTAINER_PORT}/tcp"),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("docker is installed");

    let _ = runtime.stop(&id, Duration::from_secs(5)).await;
    let _ = runtime.remove(&scope.container_name("cache"), &scope).await;
    let _ = runtime.teardown_instance_network(&scope).await;
    docker(&["volume", "rm", "-f", &scope.managed_volume_name("cache")]);

    let published = published.expect("the ports are read back");
    assert_eq!(published.len(), 1, "one port published, got {published:?}");
    let port = published[0];
    assert_eq!(port.container_port, REDIS_CONTAINER_PORT);
    assert_ne!(port.host_port, 0, "a fork never publishes on zero");
    assert_ne!(
        port.host_port, REDIS_CONTAINER_PORT,
        "a fork must not take the declared port"
    );
    let listing = String::from_utf8_lossy(&inspected.stdout).into_owned();
    assert!(
        listing.contains(&format!("127.0.0.1:{}", port.host_port)),
        "the daemon must report the same port, got `{listing}`"
    );
}
