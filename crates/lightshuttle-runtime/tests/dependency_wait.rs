//! A dependent that waits for its dependency must stop waiting the moment the
//! dependency fails or ends, at any point of the wait. Driven through the
//! in-memory `MockRuntime` testkit, whose `hold_health_of` keeps a resource
//! running without ever becoming healthy and whose `exit_with` ends it.
//!
//! Every test that could hang is bounded, so a regression reads as a failed
//! assertion instead of a stuck test run.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle,
    ResourceStatus, ResourceView,
};

const STACK: &str = r"
project:
  name: app
resources:
  db:
    container:
      image: alpine
  api:
    container:
      image: alpine
      depends_on: [db]
";

const BOUND: Duration = Duration::from_secs(2);

struct Fixture {
    manager: Arc<LifecycleManager<MockRuntime>>,
    handle: ManagerHandle<MockRuntime>,
    runtime: MockRuntime,
}

fn fixture() -> Fixture {
    let manifest = Manifest::parse(STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    Fixture {
        handle: ManagerHandle::new(Arc::clone(&manager)),
        manager,
        runtime: observer,
    }
}

impl Fixture {
    async fn view(&self, resource: &str) -> ResourceView {
        self.handle.get(resource).await.expect("resource exists")
    }

    /// Wait until `resource` runs without having passed its health check, the
    /// moment a dependent has to stop waiting for it if it never will.
    async fn wait_running_unhealthy(&self, resource: &str) {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let view = self.view(resource).await;
                if view.status == ResourceStatus::Running && !view.healthy {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("`{resource}` never ran unhealthy"));
    }

    async fn assert_failed_naming(&self, resource: &str, dependency: &str) {
        let view = self.view(resource).await;
        assert_eq!(view.status, ResourceStatus::Failed, "{resource}");
        let reason = view.last_error.unwrap_or_default();
        assert!(
            reason.contains(dependency),
            "the reason of `{resource}` must name `{dependency}`, got `{reason}`"
        );
    }
}

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(BOUND, future)
        .await
        .unwrap_or_else(|_| panic!("{what} still waiting after {BOUND:?}: it hangs"))
}

#[tokio::test]
async fn dependent_fails_when_its_dependency_fails_its_health_check() {
    let fixture = fixture();
    fixture
        .runtime
        .hold_health_of("app_db", Duration::from_millis(200));

    let outcome = bounded("start_all", fixture.manager.start_all()).await;

    assert!(outcome.is_err(), "start_all must fail, got {outcome:?}");
    fixture.assert_failed_naming("api", "db").await;
}

#[tokio::test]
async fn dependent_fails_when_its_dependency_ends_before_healthy() {
    let fixture = Arc::new(fixture());
    fixture
        .runtime
        .hold_health_of("app_db", Duration::from_secs(5));
    let starting = Arc::clone(&fixture);
    let start = tokio::spawn(async move { starting.manager.start_all().await });
    fixture.wait_running_unhealthy("db").await;

    fixture.runtime.exit_with("app_db", Some(1));

    let outcome = bounded("start_all", start).await.expect("start task joins");
    assert!(outcome.is_err(), "start_all must fail, got {outcome:?}");
    fixture.assert_failed_naming("api", "db").await;
}

#[tokio::test]
async fn restart_does_not_hang_on_a_dependency_failing_its_health_check() {
    let fixture = Arc::new(fixture());
    fixture.manager.start_all().await.expect("initial start");

    fixture
        .runtime
        .hold_health_of("app_db", Duration::from_millis(300));
    let cycling = Arc::clone(&fixture);
    let db_restart = tokio::spawn(async move { cycling.manager.restart_one("db").await });
    fixture.wait_running_unhealthy("db").await;

    let outcome = bounded(
        "restart_one of the dependent",
        fixture.manager.restart_one("api"),
    )
    .await;

    assert!(
        matches!(
            &outcome,
            Err(LifecycleError::DependencyFailed { dependency, .. }) if dependency == "db"
        ),
        "got: {outcome:?}"
    );
    fixture.assert_failed_naming("api", "db").await;
    let db_outcome = bounded("restart_one of the dependency", db_restart)
        .await
        .expect("restart task joins");
    assert!(
        matches!(db_outcome, Err(LifecycleError::HealthcheckTimeout { .. })),
        "got: {db_outcome:?}"
    );
}
