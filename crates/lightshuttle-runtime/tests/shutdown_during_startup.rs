//! A shutdown request received while the stack is still starting cancels the
//! startup and tears down whatever it had already created.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, ResourceStatus,
    ShutdownListener, ShutdownSignal,
};

const GRACE: Duration = Duration::from_secs(5);

const STACK: &str = r"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
  web:
    container:
      image: alpine
      depends_on: [db]
";

fn build_plan(yaml: &str) -> LifecyclePlan {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    LifecyclePlan::from_manifest(&manifest).expect("plan builds")
}

fn manager_with(runtime: &MockRuntime) -> Arc<LifecycleManager<MockRuntime>> {
    let (manager, _events) = LifecycleManager::new(build_plan(STACK), runtime.clone());
    Arc::new(manager)
}

/// Delivers `signal` to a fresh listener after `delay`.
fn listener_signalled_after(delay: Duration, signal: ShutdownSignal) -> ShutdownListener {
    let (sender, listener) = ShutdownListener::channel();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = sender.send(signal).await;
    });
    listener
}

async fn statuses(manager: &Arc<LifecycleManager<MockRuntime>>) -> Vec<ResourceStatus> {
    ManagerHandle::new(Arc::clone(manager))
        .list()
        .await
        .expect("list succeeds")
        .into_iter()
        .map(|view| view.status)
        .collect()
}

fn assert_every_started_resource_was_removed(runtime: &MockRuntime) {
    let removed = runtime.removed_resources();
    for started in runtime.started_resources() {
        assert!(
            removed.contains(&started),
            "`{started}` was started but never removed, removed: {removed:?}"
        );
    }
}

fn assert_all_terminal(statuses: &[ResourceStatus]) {
    assert!(
        statuses
            .iter()
            .all(|status| matches!(status, ResourceStatus::Stopped | ResourceStatus::Failed)),
        "every resource must end terminal, got {statuses:?}"
    );
}

#[tokio::test]
async fn signal_during_slow_start_leaves_no_resource_and_no_network() {
    let runtime = MockRuntime::new();
    runtime.delay_start_of("app_web", Duration::from_secs(2));
    let manager = manager_with(&runtime);
    let listener = listener_signalled_after(Duration::from_millis(300), ShutdownSignal::Interrupt);

    let outcome = tokio::time::timeout(
        Duration::from_millis(1500),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(
        matches!(outcome, Ok(Ok(()))),
        "a request during the startup is a clean stop, got {outcome:?}"
    );
    assert_every_started_resource_was_removed(&runtime);
    assert_all_terminal(&statuses(&manager).await);
    assert!(
        runtime.torn_down_networks().contains(&"app".to_owned()),
        "the project network must be removed"
    );
}

#[tokio::test]
async fn signal_during_health_wait_tears_down() {
    let runtime = MockRuntime::new();
    runtime.healthy_after_of("app_db", Duration::from_secs(5));
    let manager = manager_with(&runtime);
    let listener = listener_signalled_after(Duration::from_millis(300), ShutdownSignal::Terminate);

    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(
        matches!(outcome, Ok(Ok(()))),
        "a request during the health wait is a clean stop, got {outcome:?}"
    );
    assert!(
        runtime.started_resources().contains(&"app_db".to_owned()),
        "the database must have started for this scenario to mean anything"
    );
    assert_every_started_resource_was_removed(&runtime);
    assert_all_terminal(&statuses(&manager).await);
}

#[tokio::test]
async fn startup_in_progress_is_cancelled_not_awaited() {
    let runtime = MockRuntime::new();
    runtime.delay_start_of("app_web", Duration::from_secs(10));
    let manager = manager_with(&runtime);
    let listener = listener_signalled_after(Duration::from_millis(200), ShutdownSignal::Interrupt);
    let began = Instant::now();

    let outcome = tokio::time::timeout(
        Duration::from_secs(4),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(outcome.is_ok(), "the startup must not be awaited");
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "returned after {:?}, long before the 10 s start would end",
        began.elapsed()
    );
}

#[tokio::test]
async fn container_created_but_never_registered_is_removed() {
    let runtime = MockRuntime::new();
    runtime.suspend_after_create_of("app_web", Duration::from_secs(2));
    let manager = manager_with(&runtime);
    let listener = listener_signalled_after(Duration::from_millis(400), ShutdownSignal::Interrupt);

    let outcome = tokio::time::timeout(
        Duration::from_millis(1500),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(matches!(outcome, Ok(Ok(()))), "got {outcome:?}");
    assert!(
        runtime.started_resources().contains(&"app_web".to_owned()),
        "the container was created before the request"
    );
    assert!(
        runtime.removed_resources().contains(&"app_web".to_owned()),
        "a container created but never registered must still be removed by name"
    );
}

#[tokio::test]
async fn signal_after_full_start_still_tears_down() {
    let runtime = MockRuntime::new();
    let manager = manager_with(&runtime);
    let listener = listener_signalled_after(Duration::from_millis(600), ShutdownSignal::Interrupt);

    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(matches!(outcome, Ok(Ok(()))), "got {outcome:?}");
    assert_eq!(runtime.started_resources().len(), 2);
    assert_every_started_resource_was_removed(&runtime);
    assert!(
        statuses(&manager)
            .await
            .iter()
            .all(|status| *status == ResourceStatus::Stopped)
    );
}
