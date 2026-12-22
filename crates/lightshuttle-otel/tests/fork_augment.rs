//! `OTel` augmentation of a fork.
//!
//! The collector of the primary instance publishes on the loopback under the
//! well-known OTLP port. A process of a fork that was handed that address
//! would send its traces to the primary's collector, with nothing to show for
//! it: the exporter drops what it cannot deliver without a word. A fork
//! process reaches the collector of its own instance, on the host port the
//! daemon really bound.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use lightshuttle_manifest::{Manifest, ResourceKind};
use lightshuttle_otel::{
    CollectorConfig, SYNTHETIC_RESOURCE_NAME, augment_manifest, augment_manifest_for_scope,
};
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{InstanceKey, InstanceScope, LifecycleManager, LifecyclePlan};

const OTEL_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
const COLLECTOR_CONTAINER: &str = "demo.k_lightshuttle_otel";
const PUBLISHED_FOR_THE_FORK: u16 = 49_999;

const STACK: &str = r#"
project:
  name: demo
resources:
  worker:
    process:
      command: ["node", "worker.js"]
      port: 4000
  api:
    container:
      image: alpine
"#;

fn fork() -> InstanceScope {
    let key = InstanceKey::parse("k").expect("valid key");
    InstanceScope::keyed("demo", key, PathBuf::from("/w"))
}

fn augmented(yaml: &str, scope: &InstanceScope) -> Manifest {
    let mut manifest = Manifest::parse(yaml).expect("manifest parses");
    augment_manifest_for_scope(&mut manifest, &CollectorConfig::defaults(), scope);
    manifest
}

async fn started_process_env(
    manifest: &Manifest,
    scope: InstanceScope,
    runtime: MockRuntime,
) -> std::collections::HashMap<String, String> {
    let observer = runtime.clone();
    let plan = LifecyclePlan::from_manifest_in(manifest, scope).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("start_all succeeds");
    let started = async {
        while observer.started_processes().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), started)
        .await
        .expect("the worker started");
    observer
        .started_processes()
        .iter()
        .find(|spec| spec.resource == "worker")
        .expect("worker started")
        .env
        .clone()
}

#[tokio::test]
async fn a_fork_process_reaches_its_own_collector() {
    let scope = fork();
    let manifest = augmented(STACK, &scope);
    let runtime = MockRuntime::new();
    runtime.publish_port_of(COLLECTOR_CONTAINER, 4317, PUBLISHED_FOR_THE_FORK);

    let observer = runtime.clone();
    let env = started_process_env(&manifest, scope, runtime).await;

    let collector = observer
        .started_specs()
        .into_iter()
        .find(|spec| spec.name == COLLECTOR_CONTAINER)
        .expect("the collector of the fork started");
    assert_eq!(collector.ports.len(), 1);
    assert_eq!(
        collector.ports[0].host_port, 0,
        "a fork asks the daemon for a free host port, never the well-known one"
    );
    assert_eq!(
        env[OTEL_ENDPOINT],
        format!("http://127.0.0.1:{PUBLISHED_FOR_THE_FORK}")
    );
    for (key, value) in &env {
        assert!(
            !value.contains("4317"),
            "`{key}` must not carry the collector port of the primary, got `{value}`"
        );
    }
}

#[tokio::test]
async fn a_fork_process_fails_closed_when_its_collector_published_nothing() {
    let scope = fork();
    let manifest = augmented(STACK, &scope);
    let runtime = MockRuntime::new();
    runtime.publish_nothing_for(COLLECTOR_CONTAINER);
    let plan = LifecyclePlan::from_manifest_in(&manifest, scope).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime.clone());

    let outcome = manager.start_all().await;

    assert!(outcome.is_err(), "no collector port means no endpoint");
    assert!(
        runtime.started_processes().is_empty(),
        "the process must not start against the collector of another instance"
    );
}

#[test]
fn a_fork_container_keeps_the_collector_alias() {
    let manifest = augmented(STACK, &fork());

    let ResourceKind::Container(api) = &manifest.resources["api"] else {
        panic!("api stays a container");
    };
    assert_eq!(
        api.env.get(OTEL_ENDPOINT).map(String::as_str),
        Some("http://lightshuttle_otel:4317")
    );
}

#[test]
fn a_declared_endpoint_is_never_overwritten_in_a_fork() {
    let yaml = r#"
project:
  name: demo
resources:
  worker:
    process:
      command: ["node", "worker.js"]
      env:
        OTEL_EXPORTER_OTLP_ENDPOINT: "http://collector.internal:9999"
"#;
    let manifest = augmented(yaml, &fork());

    let ResourceKind::Process(worker) = &manifest.resources["worker"] else {
        panic!("worker stays a process");
    };
    assert_eq!(
        worker.env.get(OTEL_ENDPOINT).map(String::as_str),
        Some("http://collector.internal:9999")
    );
}

#[test]
fn the_primary_process_otel_endpoint_is_unchanged() {
    let mut through_the_scope = Manifest::parse(STACK).expect("manifest parses");
    augment_manifest_for_scope(
        &mut through_the_scope,
        &CollectorConfig::defaults(),
        &InstanceScope::primary("demo"),
    );
    let mut through_the_default = Manifest::parse(STACK).expect("manifest parses");
    augment_manifest(&mut through_the_default, &CollectorConfig::defaults());

    for manifest in [&through_the_scope, &through_the_default] {
        let ResourceKind::Process(worker) = &manifest.resources["worker"] else {
            panic!("worker stays a process");
        };
        assert_eq!(
            worker.env.get(OTEL_ENDPOINT).map(String::as_str),
            Some(format!("http://{}:4317", Ipv4Addr::LOCALHOST).as_str()),
            "the primary renders exactly the string of v0.6.1"
        );
        let ResourceKind::Container(collector) = &manifest.resources[SYNTHETIC_RESOURCE_NAME]
        else {
            panic!("the collector is a container");
        };
        assert!(
            collector.ports.is_empty(),
            "the collector of the primary is untouched: its host ports are out of scope"
        );
    }
    assert_eq!(through_the_scope, through_the_default);
}
