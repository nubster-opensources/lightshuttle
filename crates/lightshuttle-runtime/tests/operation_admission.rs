//! Admission of lifecycle operations: which transitions a status refuses, and
//! how the per-resource locks are taken all or nothing without ever waiting.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, Operation,
    ResourceStatus, StartScope,
};

fn build_plan(yaml: &str) -> LifecyclePlan {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    LifecyclePlan::from_manifest(&manifest).expect("plan builds")
}

/// `postgres` and `api` are automatic, `job` is manual, `api` and `job`
/// depend on `postgres`.
const DATABASE_STACK: &str = r"
project:
  name: app
resources:
  postgres:
    postgres:
      version: '16'
  api:
    container:
      image: alpine
      depends_on: [postgres]
  job:
    container:
      image: alpine
      start: manual
      depends_on: [postgres]
";

/// Two manual jobs sharing an automatic database.
const TWO_JOBS: &str = r"
project:
  name: app
resources:
  postgres:
    postgres:
      version: '16'
  first:
    container:
      image: alpine
      start: manual
      depends_on: [postgres]
  second:
    container:
      image: alpine
      start: manual
      depends_on: [postgres]
";

/// `parent`, `child_one` and `child_two` are all manual, the children depend
/// on the parent.
const PARENT_AND_CHILDREN: &str = r"
project:
  name: app
resources:
  parent:
    container:
      image: alpine
      start: manual
  child_one:
    container:
      image: alpine
      start: manual
      depends_on: [parent]
  child_two:
    container:
      image: alpine
      start: manual
      depends_on: [parent]
";

/// Two manual resources, `second` depends on `first`.
const MANUAL_PAIR: &str = r"
project:
  name: app
resources:
  first:
    container:
      image: alpine
      start: manual
  second:
    container:
      image: alpine
      start: manual
      depends_on: [first]
";

fn manager_for(yaml: &str) -> Arc<LifecycleManager<MockRuntime>> {
    let (manager, _events) = LifecycleManager::new(build_plan(yaml), MockRuntime::new());
    Arc::new(manager)
}

async fn running_manager_for(yaml: &str) -> Arc<LifecycleManager<MockRuntime>> {
    let manager = manager_for(yaml);
    manager.start_all().await.expect("start_all succeeds");
    manager
}

const WITH_DEPENDENTS: Operation = Operation::Start(StartScope::WithDependents);
const RESOURCE_ONLY: Operation = Operation::Start(StartScope::ResourceOnly);

#[tokio::test]
async fn start_on_running_is_invalid_transition() {
    let manager = running_manager_for(DATABASE_STACK).await;

    let err = manager
        .try_begin("api", WITH_DEPENDENTS)
        .expect_err("a running resource cannot be started");

    assert!(
        matches!(&err, LifecycleError::InvalidTransition { resource, .. } if resource == "api"),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn stop_on_stopped_is_invalid_transition() {
    let manager = running_manager_for(DATABASE_STACK).await;

    let err = manager
        .try_begin("job", Operation::Stop)
        .expect_err("a stopped resource cannot be stopped");

    assert!(
        matches!(&err, LifecycleError::InvalidTransition { resource, .. } if resource == "job"),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn restart_on_stopped_is_invalid_transition() {
    let manager = running_manager_for(DATABASE_STACK).await;

    let err = manager
        .try_begin("job", Operation::Restart)
        .expect_err("a stopped resource cannot be restarted");

    assert!(
        matches!(&err, LifecycleError::InvalidTransition { resource, .. } if resource == "job"),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn second_start_of_same_resource_is_operation_in_progress() {
    let manager = manager_for(PARENT_AND_CHILDREN);

    let _first = manager
        .try_begin("child_one", WITH_DEPENDENTS)
        .expect("first start is admitted");
    let err = manager
        .try_begin("child_one", WITH_DEPENDENTS)
        .expect_err("second start is refused");

    assert!(
        matches!(err, LifecycleError::OperationInProgress { .. }),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn start_child_while_parent_stop_holds_it_is_operation_in_progress() {
    let manager = running_manager_for(DATABASE_STACK).await;

    let _stop = manager
        .try_begin("postgres", Operation::Stop)
        .expect("stop of the database is admitted");
    let outcome = tokio::time::timeout(Duration::from_secs(1), async {
        manager.try_begin("job", RESOURCE_ONLY)
    })
    .await
    .expect("admission never waits");

    let err = outcome.expect_err("the stop holds the dependents of postgres");
    assert!(
        matches!(err, LifecycleError::OperationInProgress { .. }),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn two_starts_sharing_a_running_dependency_both_admitted() {
    let manager = running_manager_for(TWO_JOBS).await;

    let first = manager.try_begin("first", RESOURCE_ONLY);
    let second = manager.try_begin("second", RESOURCE_ONLY);

    assert!(first.is_ok(), "first start refused: {:?}", first.err());
    assert!(second.is_ok(), "second start refused: {:?}", second.err());
}

#[tokio::test]
async fn two_starts_needing_same_stopped_dependency_second_refused() {
    let manager = manager_for(PARENT_AND_CHILDREN);

    let _first = manager
        .try_begin("child_one", RESOURCE_ONLY)
        .expect("first start is admitted");
    let err = manager
        .try_begin("child_two", RESOURCE_ONLY)
        .expect_err("both would start the stopped parent");

    assert!(
        matches!(&err, LifecycleError::OperationInProgress { resource } if resource == "parent"),
        "got: {err:?}"
    );
}

/// `first` runs, its dependent `second` is held in `Starting` by a start
/// delay: the stop of `first` is refused because of `second`, not because of
/// the status of `first`, which accepts a stop.
#[tokio::test]
async fn stop_while_dependent_is_starting_is_invalid_transition() {
    let runtime = MockRuntime::new();
    runtime.delay_start_of("app_second", Duration::from_secs(60));
    let (manager, _events) = LifecycleManager::new(build_plan(MANUAL_PAIR), runtime.clone());
    let manager = Arc::new(manager);
    let handle = ManagerHandle::new(Arc::clone(&manager));
    let first = manager
        .try_begin("first", RESOURCE_ONLY)
        .expect("first start is admitted");
    manager.run_locked(&first).await.expect("first starts");
    drop(first);
    let starting = Arc::clone(&manager);
    let second = tokio::spawn(async move {
        let permit = starting.try_begin("second", RESOURCE_ONLY)?;
        starting.run_locked(&permit).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while handle.get("second").await.expect("second exists").status != ResourceStatus::Starting
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("second is seen starting");

    let err = manager
        .try_begin("first", Operation::Stop)
        .expect_err("a dependent is still starting");

    assert!(
        matches!(&err, LifecycleError::InvalidTransition { resource, .. } if resource == "second"),
        "the refusal must name the starting dependent, got: {err:?}"
    );
    second.abort();
    assert!(
        second
            .await
            .expect_err("the task was aborted")
            .is_cancelled()
    );
}

#[tokio::test]
async fn failed_admission_releases_every_lock() {
    let manager = manager_for(PARENT_AND_CHILDREN);

    let first = manager
        .try_begin("child_one", RESOURCE_ONLY)
        .expect("first start is admitted");
    manager
        .try_begin("child_two", RESOURCE_ONLY)
        .expect_err("second start is refused");
    drop(first);

    let again = manager.try_begin("child_two", RESOURCE_ONLY);
    assert!(
        again.is_ok(),
        "a refused admission must leave no lock behind: {:?}",
        again.err()
    );
}
