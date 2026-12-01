//! Criterion 11 of #386: the addresses of a resource are computed when it
//! starts and live in the node snapshot, so a resource that has not started,
//! or that has stopped, exposes none.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::{DaemonKind, MockRuntime};
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, PublishedAddress,
};

const STACK: &str = r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
  web:
    container:
      image: alpine
      ports:
        - '8080:80'
        - { mapping: 9000, scheme: tcp }
  quiet:
    container:
      image: alpine
";

const PROCESS_STACK: &str = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
      ports: [8080]
  worker:
    process:
      command: ['sleep', '60']
      depends_on: [web]
      port: 5000
";

fn handle_for(yaml: &str, runtime: MockRuntime) -> ManagerHandle<MockRuntime> {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    ManagerHandle::new(Arc::new(manager))
}

fn address(host: &str, port: u16, url: Option<&str>) -> PublishedAddress {
    PublishedAddress {
        host: host.to_owned(),
        port,
        url: url.map(str::to_owned),
    }
}

#[tokio::test]
async fn a_resource_that_has_not_started_exposes_no_address() {
    let handle = handle_for(STACK, MockRuntime::new());

    for view in handle.list().await.expect("list succeeds") {
        assert!(
            view.addresses.is_empty(),
            "`{}` has not started, got {:?}",
            view.name,
            view.addresses
        );
    }
}

#[tokio::test]
async fn a_started_resource_exposes_one_address_per_published_port() {
    let handle = handle_for(STACK, MockRuntime::new());
    handle.manager().start_all().await.expect("start_all");

    let web = handle.get("web").await.expect("get web");
    assert_eq!(
        web.addresses,
        vec![
            address("localhost", 8080, Some("http://localhost:8080/")),
            address("localhost", 9000, None),
        ]
    );

    let cache = handle.get("cache").await.expect("get cache");
    assert_eq!(cache.addresses, vec![address("localhost", 6379, None)]);

    let quiet = handle.get("quiet").await.expect("get quiet");
    assert!(quiet.addresses.is_empty(), "no port, no address");
}

#[tokio::test]
async fn list_and_get_agree_on_the_addresses() {
    let handle = handle_for(STACK, MockRuntime::new());
    handle.manager().start_all().await.expect("start_all");

    let listed = handle.list().await.expect("list");
    let web = listed.iter().find(|view| view.name == "web").expect("web");
    assert_eq!(
        web.addresses,
        handle.get("web").await.expect("get").addresses
    );
    assert!(!web.addresses.is_empty());
}

#[tokio::test]
async fn a_stopped_resource_exposes_no_address() {
    let handle = handle_for(STACK, MockRuntime::new());
    handle.manager().start_all().await.expect("start_all");
    handle
        .manager()
        .stop_all(Duration::from_secs(1))
        .await
        .expect("stop_all");

    for view in handle.list().await.expect("list succeeds") {
        assert!(
            view.addresses.is_empty(),
            "`{}` has stopped, got {:?}",
            view.name,
            view.addresses
        );
    }
}

#[tokio::test]
async fn a_restarted_resource_exposes_its_addresses_again() {
    let handle = handle_for(STACK, MockRuntime::new());
    handle.manager().start_all().await.expect("start_all");

    handle.restart("web").await.expect("restart");

    let web = handle.get("web").await.expect("get web");
    assert_eq!(web.addresses.len(), 2, "got {:?}", web.addresses);
}

#[tokio::test]
async fn a_process_is_shown_on_the_loopback_under_a_desktop_daemon() {
    let runtime = MockRuntime::new();
    runtime.simulate_daemon(DaemonKind::DockerDesktop);
    let handle = handle_for(PROCESS_STACK, runtime);
    handle.manager().start_all().await.expect("start_all");

    let worker = handle.get("worker").await.expect("get worker");
    assert_eq!(
        worker.addresses,
        vec![address("localhost", 5000, Some("http://localhost:5000/"))]
    );
}

#[tokio::test]
async fn a_process_is_shown_on_the_gateway_it_listens_on() {
    let gateway = "172.20.0.1".parse().expect("valid address literal");
    let runtime = MockRuntime::new();
    runtime.simulate_daemon(DaemonKind::Linux { gateway });
    let handle = handle_for(PROCESS_STACK, runtime);
    handle.manager().start_all().await.expect("start_all");

    let worker = handle.get("worker").await.expect("get worker");
    assert_eq!(
        worker.addresses,
        vec![address("172.20.0.1", 5000, Some("http://172.20.0.1:5000/"))],
        "criterion 6: the address shown is the address the process listens on"
    );
}
