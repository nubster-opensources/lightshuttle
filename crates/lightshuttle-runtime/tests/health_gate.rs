//! A resource that declares a healthcheck is not ready until the probe has
//! passed (#441). Driven through the in-memory `MockRuntime` under tokio's
//! paused clock, so minutes of waiting cost nothing.

use lightshuttle_runtime::InstanceScope;
use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    ContainerStatus, LifecycleError, LifecycleManager, LifecyclePlan, ResourceRuntime,
    ResourceSpec, from_resource,
};
use tokio::time::Instant;

const WITH_PROBE: &str = r"
project:
  name: app
resources:
  db:
    container:
      image: alpine
      healthcheck:
        test: ['CMD', 'true']
        interval: 10s
        timeout: 3s
        retries: 5
        start_period: 0s
";

const WITHOUT_PROBE: &str = r"
project:
  name: app
resources:
  db:
    container:
      image: alpine
";

const DEPENDENT_STACK: &str = r"
project:
  name: app
resources:
  db:
    container:
      image: alpine
      healthcheck:
        test: ['CMD', 'true']
        interval: 10s
        timeout: 3s
        retries: 20
        start_period: 0s
  api:
    container:
      image: alpine
      depends_on: [db]
";

fn spec_of(yaml: &str) -> ResourceSpec {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let kind = manifest.resources.get("db").expect("db exists");
    from_resource(&InstanceScope::primary("app"), "db", kind)
        .expect("spec built")
        .spec
}

fn manager(yaml: &str, runtime: MockRuntime) -> Arc<LifecycleManager<MockRuntime>> {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    Arc::new(manager)
}

#[tokio::test(start_paused = true)]
async fn inspect_is_starting_while_the_probe_is_pending() {
    let runtime = MockRuntime::new();
    runtime.healthy_after_of("app_db", Duration::from_secs(5));
    let id = runtime
        .start(&spec_of(WITH_PROBE))
        .await
        .expect("container starts");

    assert_eq!(
        runtime.inspect(&id).await.expect("inspect"),
        ContainerStatus::Starting,
        "a declared probe with no result yet is not ready"
    );

    tokio::time::sleep(Duration::from_secs(6)).await;

    assert_eq!(
        runtime.inspect(&id).await.expect("inspect"),
        ContainerStatus::Healthy,
        "the probe has passed by now"
    );
}

#[tokio::test(start_paused = true)]
async fn inspect_is_running_for_a_container_without_a_probe() {
    let runtime = MockRuntime::new();
    let id = runtime
        .start(&spec_of(WITHOUT_PROBE))
        .await
        .expect("container starts");

    assert_eq!(
        runtime.inspect(&id).await.expect("inspect"),
        ContainerStatus::Running,
        "a container without a probe is running at once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_held_probe_stays_starting() {
    let runtime = MockRuntime::new();
    runtime.hold_health_of("app_db", Duration::from_secs(1_000));
    let id = runtime
        .start(&spec_of(WITH_PROBE))
        .await
        .expect("container starts");

    for seconds in [0_u64, 10, 500, 5_000] {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        assert_eq!(
            runtime.inspect(&id).await.expect("inspect"),
            ContainerStatus::Starting,
            "a held probe never passes (after {seconds} s more)"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_dependent_never_starts_before_its_dependency_probe_passes() {
    let runtime = MockRuntime::new();
    runtime.healthy_after_of("app_db", Duration::from_secs(100));
    let observer = runtime.clone();
    let manager = manager(DEPENDENT_STACK, runtime);

    let begun = Instant::now();
    manager.start_all().await.expect("stack starts");

    assert!(
        begun.elapsed() >= Duration::from_secs(100),
        "the dependent started after only {:?}",
        begun.elapsed()
    );
    assert_eq!(observer.started_resources(), ["app_db", "app_api"]);
}

#[tokio::test(start_paused = true)]
async fn a_probe_pending_past_the_budget_times_out() {
    let runtime = MockRuntime::new();
    runtime.hold_health_of("app_db", Duration::from_secs(10_000));
    let observer = runtime.clone();
    let manager = manager(DEPENDENT_STACK, runtime);

    let outcome = manager.start_all().await;

    // 0 s start period + 20 retries * (10 s interval + 3 s timeout) = 260 s.
    match outcome {
        Err(LifecycleError::HealthcheckTimeout { resource, timeout }) => {
            assert_eq!(resource, "db");
            assert_eq!(timeout, Duration::from_secs(260));
        }
        other => panic!("expected HealthcheckTimeout, got {other:?}"),
    }
    assert_eq!(
        observer.started_resources(),
        ["app_db"],
        "the dependent must never start"
    );
}

#[tokio::test(start_paused = true)]
async fn a_resource_without_a_probe_does_not_wait_for_a_pending_state() {
    let runtime = MockRuntime::new();
    let manager = manager(WITHOUT_PROBE, runtime);

    let begun = Instant::now();
    manager
        .start_all()
        .await
        .expect("a resource without a probe starts");

    assert!(
        begun.elapsed() < Duration::from_secs(1),
        "no probe means no health wait, took {:?}",
        begun.elapsed()
    );
}
