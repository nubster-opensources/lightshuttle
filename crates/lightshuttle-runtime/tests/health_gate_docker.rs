//! The health gate against a live Docker daemon (#441).
//!
//! A container whose healthcheck has not passed yet must not be reported
//! ready, and a dependent of a `postgres` resource must never start before
//! `pg_isready` has succeeded. Each test is `#[ignore]`, skips gracefully when
//! Docker is absent and tears down through the RAII guard.
//!
//! Run with:
//! `cargo test -p lightshuttle-runtime --test health_gate_docker -- --ignored --nocapture`.

mod common;

use lightshuttle_runtime::InstanceScope;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{
    ContainerStatus, DockerRuntime, LifecycleManager, LifecyclePlan, ResourceId, ResourceRuntime,
    ResourceSpec, RuntimeError, from_resource,
};

/// Time the slow probe waits before its first pass.
const SLOW_PROBE_DELAY_SECONDS: u64 = 8;

/// Generous deadline: a cold runner may pull the image first.
const GATE_DEADLINE: Duration = Duration::from_secs(90);

fn slow_probe_stack(project: &str) -> String {
    format!(
        r#"
project:
  name: {project}
resources:
  slow:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep {SLOW_PROBE_DELAY_SECONDS}; touch /ready; sleep 600"]
      healthcheck:
        test: ["CMD-SHELL", "test -f /ready"]
        interval: "1s"
        timeout: "2s"
        retries: 3
        start_period: "1s"
"#
    )
}

fn never_passing_probe_stack(project: &str) -> String {
    format!(
        r#"
project:
  name: {project}
resources:
  stuck:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep 600"]
      healthcheck:
        test: ["CMD-SHELL", "false"]
        interval: "1s"
        timeout: "2s"
        retries: 1000
        start_period: "0s"
"#
    )
}

fn no_probe_stack(project: &str) -> String {
    format!(
        r#"
project:
  name: {project}
resources:
  plain:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep 600"]
"#
    )
}

fn spec_of(yaml: &str, project: &str, resource: &str) -> ResourceSpec {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let kind = manifest.resources.get(resource).expect("resource exists");
    from_resource(&InstanceScope::primary(project), resource, kind)
        .expect("spec built")
        .spec
}

fn container_has_ready_marker(name: &str) -> bool {
    Command::new("docker")
        .args(["exec", name, "test", "-f", "/ready"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn inspect_reports_starting_then_healthy_for_a_slow_probe() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }
    let project = common::unique_project("gate-inspect");
    let _guard = common::ProjectCleanup::new(project.clone());
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let id = runtime
        .start(&spec_of(&slow_probe_stack(&project), &project, "slow"))
        .await
        .expect("container starts");

    assert_eq!(
        runtime.inspect(&id).await.expect("inspect"),
        ContainerStatus::Starting,
        "a probe with no result yet is not ready"
    );

    runtime
        .wait_healthy(&id, GATE_DEADLINE)
        .await
        .expect("the probe eventually passes");
    assert_eq!(
        runtime.inspect(&id).await.expect("inspect"),
        ContainerStatus::Healthy
    );
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn wait_healthy_waits_for_the_first_passing_probe() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }
    let project = common::unique_project("gate-wait");
    let _guard = common::ProjectCleanup::new(project.clone());
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let id = runtime
        .start(&spec_of(&slow_probe_stack(&project), &project, "slow"))
        .await
        .expect("container starts");

    runtime
        .wait_healthy(&id, GATE_DEADLINE)
        .await
        .expect("the probe eventually passes");

    assert!(
        container_has_ready_marker(id.as_str()),
        "wait_healthy returned before the probe could have passed"
    );
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn wait_healthy_times_out_when_the_probe_never_passes() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }
    let project = common::unique_project("gate-timeout");
    let _guard = common::ProjectCleanup::new(project.clone());
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let id = runtime
        .start(&spec_of(
            &never_passing_probe_stack(&project),
            &project,
            "stuck",
        ))
        .await
        .expect("container starts");

    let outcome = runtime.wait_healthy(&id, Duration::from_secs(5)).await;

    assert!(
        matches!(outcome, Err(RuntimeError::Timeout { .. })),
        "a probe that never passes must time out, got {outcome:?}"
    );
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_container_without_a_probe_is_running_and_ready_at_once() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }
    let project = common::unique_project("gate-plain");
    let _guard = common::ProjectCleanup::new(project.clone());
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let id = runtime
        .start(&spec_of(&no_probe_stack(&project), &project, "plain"))
        .await
        .expect("container starts");

    assert_eq!(
        runtime.inspect(&id).await.expect("inspect"),
        ContainerStatus::Running
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        runtime.wait_healthy(&id, GATE_DEADLINE),
    )
    .await
    .expect("wait_healthy must not wait for a container without a probe")
    .expect("a container without a probe is ready");
}

/// The manifest of the issue: a dependent that asks the database whether it
/// accepts connections the instant it starts.
fn postgres_dependent_stack(project: &str) -> String {
    format!(
        r#"
project:
  name: {project}
resources:
  db:
    postgres:
      version: "16"
  probe:
    container:
      image: postgres:16-alpine
      depends_on: [db]
      command: ["sh", "-c", "pg_isready -h db -U postgres && echo READY || echo NOT_READY; sleep 600"]
"#
    )
}

async fn logs_of(observer: &DockerRuntime, id: &ResourceId) -> String {
    let mut text = String::new();
    if let Ok(mut stream) = observer.logs(id, false).await {
        while let Some(Ok(chunk)) = stream.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.bytes));
        }
    }
    text
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn a_dependent_of_postgres_starts_only_after_pg_isready_passes() {
    if !common::docker_available() {
        eprintln!("skipping: docker not available");
        return;
    }
    let project = common::unique_project("gate-pg");
    let _guard = common::ProjectCleanup::new(project.clone());
    let manifest = Manifest::parse(&postgres_dependent_stack(&project)).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    let observer = DockerRuntime::connect().expect("Docker daemon reachable");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);

    manager.start_all().await.expect("the stack must start");

    let probe = ResourceId::new(format!("{project}_probe"));
    let logs = tokio::time::timeout(GATE_DEADLINE, async {
        loop {
            let text = logs_of(&observer, &probe).await;
            if text.contains("READY") {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the dependent never reported");

    assert!(
        !logs.contains("NOT_READY"),
        "the dependent started before the database accepted connections: {logs}"
    );
}
