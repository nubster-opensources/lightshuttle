//! What a native process is told about another native process, as the
//! lifecycle manager applies it.
//!
//! A process is bound to the address `process_bind_address` answers for its
//! project: the loopback under Docker Desktop or when the project holds no
//! container, the project network gateway on a bare Linux engine as soon as
//! the project holds one. A process bound to the gateway is not reachable
//! through `127.0.0.1` (`docs/design/process-networking.md`, fact 4), so the
//! address handed to a process consuming it must be the one it listens on.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::{DaemonKind, MockRuntime};
use lightshuttle_runtime::{LifecycleManager, LifecyclePlan};

const GATEWAY: &str = "172.19.0.1";

/// A container, a process `api` that waits for it, and a process `web` that
/// consumes `api` and a managed database.
const PROJECT_WITH_A_CONTAINER: &str = r#"
project:
  name: acme
resources:
  db:
    postgres:
      version: "16"
  cache:
    container:
      image: alpine
      ports: ["6379:6379"]
  api:
    process:
      command: ["node", "api.js"]
      port: 3000
      depends_on: [cache]
  web:
    process:
      command: ["node", "web.js"]
      depends_on: [api, db]
      env:
        API_HOST: "${resources.api.host}"
        API_PORT: "${resources.api.port}"
        DB_HOST: "${resources.db.host}"
"#;

async fn web_environment(daemon: DaemonKind) -> HashMap<String, String> {
    let manifest =
        Manifest::parse(PROJECT_WITH_A_CONTAINER).expect("the manifest under test must parse");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("the plan must build");
    let runtime = MockRuntime::new();
    runtime.simulate_daemon(daemon);
    let observer = runtime.clone();

    let (manager, _events) = LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("the stack must start");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(spec) = observer
            .started_processes()
            .into_iter()
            .find(|spec| spec.resource == "web")
        {
            return spec.env.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "`web` was never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_process_reaches_a_process_on_the_gateway_on_a_linux_engine_with_a_container() {
    let gateway: IpAddr = GATEWAY.parse().expect("valid address literal");
    let environment = web_environment(DaemonKind::Linux { gateway }).await;

    assert_eq!(
        environment.get("API_HOST").map(String::as_str),
        Some(GATEWAY),
        "`api` listens on the project gateway, so `127.0.0.1` would not reach it; got: {environment:?}"
    );
    assert_eq!(
        environment.get("LSH_API_HOST").map(String::as_str),
        Some(GATEWAY),
        "the automatic variable must agree with the interpolated reference"
    );
    assert_eq!(
        environment.get("API_PORT").map(String::as_str),
        Some("3000")
    );
}

#[tokio::test]
async fn a_process_reaches_a_process_on_the_loopback_under_docker_desktop() {
    let environment = web_environment(DaemonKind::DockerDesktop).await;

    assert_eq!(
        environment.get("API_HOST").map(String::as_str),
        Some("127.0.0.1")
    );
}

#[tokio::test]
async fn a_managed_resource_stays_on_the_loopback_for_a_process_on_a_linux_engine() {
    let gateway: IpAddr = GATEWAY.parse().expect("valid address literal");
    let environment = web_environment(DaemonKind::Linux { gateway }).await;

    assert_eq!(
        environment.get("DB_HOST").map(String::as_str),
        Some("127.0.0.1"),
        "a managed resource publishes on the host loopback whatever binds the processes"
    );
}

/// A process that exposes no address can still be waited for: only a
/// reference to an address is a mistake.
#[tokio::test]
async fn a_bare_depends_on_a_process_without_a_port_starts() {
    let yaml = r#"
project:
  name: acme
resources:
  worker:
    process:
      command: ["node", "worker.js"]
  web:
    process:
      command: ["node", "web.js"]
      depends_on: [worker]
"#;
    let manifest = Manifest::parse(yaml).expect("a bare dependency is accepted by validation");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("the plan must build");

    let (manager, _events) = LifecycleManager::new(plan, MockRuntime::new());

    manager
        .start_all()
        .await
        .expect("a `depends_on` alone must not ask the portless process for an address");
}

/// The refusal of a reference is decided by manifest validation, before
/// anything starts, and names the process that has no port.
#[test]
fn a_reference_to_the_address_of_a_process_without_a_port_is_refused_naming_it() {
    for property in ["port", "url", "host"] {
        let yaml = format!(
            r#"
project:
  name: acme
resources:
  worker:
    process:
      command: ["node", "worker.js"]
  web:
    process:
      command: ["node", "web.js"]
      env:
        WORKER: "${{resources.worker.{property}}}"
"#
        );

        let error = Manifest::parse(&yaml)
            .expect_err("a reference to the address of a portless process must be refused");

        let message = error.to_string();
        assert!(
            message.contains("`worker`") && message.contains("no `port`"),
            "the message must name `worker` and say it declares no port, got: {message}"
        );
    }
}
