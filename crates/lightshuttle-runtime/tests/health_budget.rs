//! The time a resource gets to become healthy follows its declared
//! healthcheck instead of a fixed 60 seconds. Driven through the in-memory
//! `MockRuntime` under tokio's paused clock, so minutes of waiting cost
//! nothing.

use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleEvent, LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle,
};

/// 0 s start period + 20 retries * (10 s interval + 3 s timeout) = 260 s.
const SLOW_STACK: &str = r"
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
";

fn manager(runtime: MockRuntime) -> std::sync::Arc<LifecycleManager<MockRuntime>> {
    let manifest = Manifest::parse(SLOW_STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    std::sync::Arc::new(manager)
}

#[tokio::test(start_paused = true)]
async fn a_resource_healthy_after_the_default_minute_but_within_its_budget_becomes_healthy() {
    let runtime = MockRuntime::new();
    runtime.healthy_after_of("app_db", Duration::from_secs(100));
    let manager = manager(runtime);

    manager
        .start_all()
        .await
        .expect("a resource healthy at 100 s is within a 260 s budget");

    let view = ManagerHandle::new(manager)
        .get("db")
        .await
        .expect("resource exists");
    assert!(view.healthy, "the resource must be healthy");
}

#[tokio::test(start_paused = true)]
async fn the_timeout_reports_the_effective_budget() {
    let runtime = MockRuntime::new();
    runtime.hold_health_of("app_db", Duration::from_secs(1_000));
    let manifest = Manifest::parse(SLOW_STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, mut events) = LifecycleManager::new(plan, runtime);

    let outcome = manager.start_all().await;

    match outcome {
        Err(LifecycleError::HealthcheckTimeout { resource, timeout }) => {
            assert_eq!(resource, "db");
            assert_eq!(timeout, Duration::from_secs(260));
        }
        other => panic!("expected HealthcheckTimeout, got {other:?}"),
    }
    // The rollback of `start_all` stops the resource, so the event is where
    // the failure stays visible.
    let mut failure = None;
    while let Ok(event) = events.try_recv() {
        if let LifecycleEvent::ResourceFailed { name, error } = event
            && name == "db"
        {
            failure = Some(error);
        }
    }
    let reason = failure.expect("a ResourceFailed event for `db`");
    assert!(
        reason.contains("260s"),
        "the failure reason must carry the effective budget, got `{reason}`"
    );
}
