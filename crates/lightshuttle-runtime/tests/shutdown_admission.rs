//! `stop_all` closes admission first and catches up with operations in flight.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleHandle, LifecycleHandleError, LifecycleManager, LifecyclePlan,
    ManagerHandle, Operation, ResourceStatus, StartScope,
};

const GRACE: Duration = Duration::from_secs(5);

/// `web` is automatic, `job` is manual.
const STACK: &str = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
  job:
    container:
      image: alpine
      start: manual
";

async fn running_manager(runtime: &MockRuntime) -> Arc<LifecycleManager<MockRuntime>> {
    let manifest = Manifest::parse(STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime.clone());
    manager.start_all().await.expect("start_all succeeds");
    Arc::new(manager)
}

fn is_stopping_refusal(error: &LifecycleError) -> bool {
    matches!(error, LifecycleError::InvalidTransition { status, .. } if status == "stopping")
}

fn last_call_on(runtime: &MockRuntime, container: &str) -> Option<String> {
    runtime
        .call_journal()
        .into_iter()
        .rfind(|entry| entry.ends_with(container))
}

#[tokio::test]
async fn restart_in_flight_at_shutdown_leaves_nothing_running() {
    let runtime = MockRuntime::new();
    let manager = running_manager(&runtime).await;
    runtime.delay_start_of("app_web", Duration::from_millis(400));

    let restarting = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.restart_one("web").await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = manager.stop_all(GRACE).await;
    let _ = restarting.await;

    assert_eq!(
        last_call_on(&runtime, "app_web").as_deref(),
        Some("remove app_web"),
        "the container started by the late restart must be removed, journal: {:?}",
        runtime.call_journal()
    );
    let views = ManagerHandle::new(Arc::clone(&manager))
        .list()
        .await
        .expect("list succeeds");
    let web = views.iter().find(|view| view.name == "web").expect("web");
    assert_eq!(web.status, ResourceStatus::Stopped);
}

#[tokio::test]
async fn start_after_close_admission_is_refused_with_invalid_transition() {
    let runtime = MockRuntime::new();
    let manager = running_manager(&runtime).await;

    manager.close_admission();

    for (resource, operation) in [
        ("job", Operation::Start(StartScope::WithDependents)),
        ("web", Operation::Stop),
        ("web", Operation::Restart),
    ] {
        let refusal = manager
            .try_begin(resource, operation)
            .expect_err("admission is closed");
        assert!(
            is_stopping_refusal(&refusal),
            "{operation:?} on `{resource}` got {refusal:?}"
        );
    }
}

#[tokio::test]
async fn no_operation_is_admitted_once_stop_all_has_begun() {
    let runtime = MockRuntime::new();
    runtime.hold_stop_of("app_web", Duration::from_millis(800));
    let manager = running_manager(&runtime).await;

    let stopping = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.stop_all(GRACE).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;

    let during_restart = manager.restart_one("web").await.expect_err("refused");
    let during_start = manager
        .try_begin("job", Operation::Start(StartScope::ResourceOnly))
        .expect_err("refused");
    assert!(is_stopping_refusal(&during_restart), "{during_restart:?}");
    assert!(is_stopping_refusal(&during_start), "{during_start:?}");

    let _ = stopping.await;
    let after_start = manager
        .try_begin("job", Operation::Start(StartScope::ResourceOnly))
        .expect_err("still refused after the teardown");
    assert!(is_stopping_refusal(&after_start), "{after_start:?}");
}

#[tokio::test]
async fn handle_maps_closed_admission_to_conflict() {
    let runtime = MockRuntime::new();
    let manager = running_manager(&runtime).await;
    let handle = ManagerHandle::new(Arc::clone(&manager));

    manager.close_admission();

    let refusal = handle
        .try_admit("job", Operation::Start(StartScope::ResourceOnly))
        .expect_err("admission is closed");
    assert!(
        matches!(
            &refusal,
            LifecycleHandleError::InvalidTransition { status, .. } if status == "stopping"
        ),
        "got {refusal:?}"
    );
}

#[tokio::test]
async fn operation_that_outlives_the_grace_does_not_leave_a_container() {
    let runtime = MockRuntime::new();
    let manager = running_manager(&runtime).await;
    runtime.delay_start_of("app_web", Duration::from_millis(500));

    let restarting = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.restart_one("web").await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = manager.stop_all(Duration::from_millis(100)).await;
    let _ = restarting.await;

    assert_eq!(
        last_call_on(&runtime, "app_web").as_deref(),
        Some("remove app_web"),
        "nothing may be left behind by an operation longer than the grace, journal: {:?}",
        runtime.call_journal()
    );
}

#[tokio::test]
async fn close_admission_is_idempotent_and_never_reopens() {
    let runtime = MockRuntime::new();
    let manager = running_manager(&runtime).await;
    assert!(!manager.is_admission_closed());

    manager.close_admission();
    manager.close_admission();

    assert!(manager.is_admission_closed());
    manager.stop_all(GRACE).await.expect("stop_all succeeds");
    assert!(manager.is_admission_closed(), "stop_all must not reopen it");
}
