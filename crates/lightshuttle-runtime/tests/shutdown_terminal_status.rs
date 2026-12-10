//! After `stop_all` every resource holds a terminal status, whatever happened.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleEvent, LifecycleHandle, LifecycleManager, LifecyclePlan,
    ManagerHandle, ResourceStatus,
};

const GRACE: Duration = Duration::from_secs(5);

/// `api` depends on `db`, `worker` on `api`, `job` is manual.
const STACK: &str = r"
project:
  name: app
resources:
  db:
    postgres:
      version: '16'
  api:
    container:
      image: alpine
      depends_on: [db]
  worker:
    container:
      image: alpine
      depends_on: [api]
  job:
    container:
      image: alpine
      start: manual
";

fn new_manager(
    runtime: &MockRuntime,
) -> (
    Arc<LifecycleManager<MockRuntime>>,
    tokio::sync::broadcast::Receiver<LifecycleEvent>,
) {
    let manifest = Manifest::parse(STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, events) = LifecycleManager::new(plan, runtime.clone());
    (Arc::new(manager), events)
}

async fn status_of(manager: &Arc<LifecycleManager<MockRuntime>>, name: &str) -> ResourceStatus {
    ManagerHandle::new(Arc::clone(manager))
        .get(name)
        .await
        .expect("resource exists")
        .status
}

async fn all_statuses(
    manager: &Arc<LifecycleManager<MockRuntime>>,
) -> Vec<(String, ResourceStatus)> {
    ManagerHandle::new(Arc::clone(manager))
        .list()
        .await
        .expect("list succeeds")
        .into_iter()
        .map(|view| (view.name, view.status))
        .collect()
}

fn assert_all_terminal(statuses: &[(String, ResourceStatus)]) {
    for (name, status) in statuses {
        assert!(
            matches!(status, ResourceStatus::Stopped | ResourceStatus::Failed),
            "`{name}` ended {status:?}, in {statuses:?}"
        );
    }
}

#[tokio::test]
async fn failed_stop_publishes_failed_not_running() {
    let runtime = MockRuntime::new();
    let (manager, mut events) = new_manager(&runtime);
    manager.start_all().await.expect("start_all succeeds");
    runtime.fail_stop_on("app_api");

    let outcome = manager.stop_all(GRACE).await;

    assert!(
        matches!(&outcome, Err(LifecycleError::Stop { resource, .. }) if resource == "api"),
        "got {outcome:?}"
    );
    assert_eq!(status_of(&manager, "api").await, ResourceStatus::Failed);
    let mut failed_events = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LifecycleEvent::ResourceFailed { name, .. } = event {
            failed_events.push(name);
        }
    }
    assert_eq!(failed_events, vec!["api".to_owned()]);
    assert!(
        runtime.removed_resources().contains(&"app_api".to_owned()),
        "the container is removed even when its stop failed"
    );
}

#[tokio::test]
async fn every_node_ends_terminal_after_stop_all() {
    let runtime = MockRuntime::new();
    runtime.delay_start_of("app_api", Duration::from_secs(30));
    let (manager, _events) = new_manager(&runtime);
    let starting = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.start_all().await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    starting.abort();
    let _ = starting.await;

    let _ = manager.stop_all(GRACE).await;

    assert_all_terminal(&all_statuses(&manager).await);
}

#[tokio::test]
async fn pending_node_without_container_becomes_stopped() {
    let runtime = MockRuntime::new();
    let (manager, _events) = new_manager(&runtime);
    assert_eq!(status_of(&manager, "worker").await, ResourceStatus::Pending);

    manager.stop_all(GRACE).await.expect("nothing to fail");

    assert_eq!(status_of(&manager, "worker").await, ResourceStatus::Stopped);
    assert_all_terminal(&all_statuses(&manager).await);
}

#[tokio::test]
async fn network_is_torn_down_even_when_a_stop_failed() {
    let runtime = MockRuntime::new();
    let (manager, _events) = new_manager(&runtime);
    manager.start_all().await.expect("start_all succeeds");
    runtime.fail_stop_on("app_api");

    let _ = manager.stop_all(GRACE).await;

    assert_eq!(runtime.torn_down_networks(), vec!["app".to_owned()]);
}
