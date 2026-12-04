//! Happy-path tests for `ManagerHandle` driven through the in-memory
//! `MockRuntime` testkit.

use std::sync::Arc;

use lightshuttle_manifest::Manifest;
use lightshuttle_manifest::StartMode;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LifecycleManager, LifecyclePlan,
    LogChunkStream, ManagerHandle, Operation, OperationPermit, ResourceStatus, ResourceView,
    StartScope,
};

fn build_plan(yaml: &str) -> LifecyclePlan {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    LifecyclePlan::from_manifest(&manifest).expect("plan builds")
}

const STACK: &str = r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
  api:
    container:
      image: alpine
      depends_on: [cache]
";

async fn started_handle() -> ManagerHandle<MockRuntime> {
    let plan = build_plan(STACK);
    let runtime = MockRuntime::new();
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("start_all succeeds");
    ManagerHandle::new(Arc::new(manager))
}

#[tokio::test]
async fn list_returns_one_view_per_resource_in_topological_order() {
    let handle = started_handle().await;

    let views = handle.list().await.expect("list succeeds");
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].name, "cache");
    assert_eq!(views[1].name, "api");
    assert_eq!(views[0].kind, "redis");
    assert_eq!(views[1].kind, "container");
    assert!(views.iter().all(|v| v.status == ResourceStatus::Running));
    assert!(views.iter().all(|v| v.healthy));
    assert!(views.iter().all(|v| v.started_at.is_some()));
    assert!(views.iter().all(|v| v.last_error.is_none()));
}

#[tokio::test]
async fn get_returns_view_for_known_resource() {
    let handle = started_handle().await;

    let view = handle.get("cache").await.expect("get succeeds");
    assert_eq!(view.name, "cache");
    assert_eq!(view.kind, "redis");
    assert_eq!(view.status, ResourceStatus::Running);
    assert!(view.healthy);
    assert!(view.image.starts_with("redis:"));
}

#[tokio::test]
async fn get_rejects_unknown_resource() {
    let handle = started_handle().await;

    let err = handle.get("nope").await.expect_err("unknown rejected");
    assert!(matches!(err, LifecycleHandleError::UnknownResource(name) if name == "nope"));
}

#[tokio::test]
async fn restart_succeeds_for_known_resource() {
    let handle = started_handle().await;

    handle
        .restart("cache")
        .await
        .expect("restart succeeds for a running resource");

    // The resource is healthy again after the restart cycle.
    let view = handle.get("cache").await.expect("get after restart");
    assert_eq!(view.status, ResourceStatus::Running);
    assert!(view.healthy);
}

#[tokio::test]
async fn restart_rejects_unknown_resource() {
    let handle = started_handle().await;

    let err = handle.restart("nope").await.expect_err("unknown rejected");
    assert!(matches!(err, LifecycleHandleError::UnknownResource(name) if name == "nope"));
}

#[tokio::test]
async fn logs_returns_a_stream_for_known_running_resource() {
    let handle = started_handle().await;

    let _stream = handle
        .logs("cache", false)
        .await
        .expect("logs stream available");
}

#[tokio::test]
async fn logs_rejects_unknown_resource() {
    let handle = started_handle().await;

    // `LogChunkStream` is not `Debug`, so map the `Ok` side away before
    // unwrapping the expected error.
    let err = handle
        .logs("nope", false)
        .await
        .map(|_| ())
        .expect_err("unknown rejected");
    assert!(matches!(err, LifecycleHandleError::UnknownResource(name) if name == "nope"));
}

const ON_DEMAND_STACK: &str = r"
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

async fn on_demand_handle() -> (ManagerHandle<MockRuntime>, MockRuntime) {
    let plan = build_plan(ON_DEMAND_STACK);
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    manager.start_all().await.expect("start_all succeeds");
    (ManagerHandle::new(Arc::new(manager)), observer)
}

#[tokio::test]
async fn view_carries_start_mode_and_exit_code() {
    let (handle, runtime) = on_demand_handle().await;

    assert_eq!(
        handle.get("postgres").await.expect("get").start,
        StartMode::Automatic
    );
    let job = handle.get("job").await.expect("get");
    assert_eq!(job.start, StartMode::Manual);
    assert_eq!(job.exit_code, None);

    let permit = handle
        .try_admit("job", Operation::Start(StartScope::ResourceOnly))
        .expect("the job is admitted");
    handle
        .run_with_permit(permit)
        .await
        .expect("the job starts");
    runtime.exit_with("app_job", Some(0));
    let ended = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let view = handle.get("job").await.expect("get");
            if view.status == ResourceStatus::Stopped {
                return view;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the job is seen finished");
    assert_eq!(ended.exit_code, Some(0));
}

#[tokio::test]
async fn handle_maps_operation_in_progress() {
    let (handle, _runtime) = on_demand_handle().await;

    let _held = handle
        .try_admit("job", Operation::Start(StartScope::ResourceOnly))
        .expect("first admission");
    let err = handle
        .try_admit("job", Operation::Start(StartScope::ResourceOnly))
        .expect_err("second admission is refused");

    assert!(
        matches!(err, LifecycleHandleError::OperationInProgress(_)),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn handle_maps_invalid_transition() {
    let (handle, _runtime) = on_demand_handle().await;

    let err = handle
        .try_admit("api", Operation::Start(StartScope::WithDependents))
        .expect_err("a running resource cannot be started");

    assert!(
        matches!(
            &err,
            LifecycleHandleError::InvalidTransition { resource, status }
                if resource == "api" && status == "running"
        ),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn handle_refuses_restart_when_a_dependency_is_down() {
    let (handle, runtime) = on_demand_handle().await;
    runtime.exit_with("app_postgres", Some(1));
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while handle.get("postgres").await.expect("get").status != ResourceStatus::Failed {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("postgres is seen failed");

    let err = handle
        .try_admit("api", Operation::Restart)
        .expect_err("a restart that could not come back up is refused at admission");

    assert!(
        matches!(
            &err,
            LifecycleHandleError::DependencyNotReady { resource, dependency }
                if resource == "api" && dependency == "postgres"
        ),
        "got: {err:?}"
    );
    assert_eq!(
        handle.get("api").await.expect("get").status,
        ResourceStatus::Running,
        "nothing is stopped when the restart is refused"
    );
}

/// A handle that implements only the required methods, so the defaults of
/// `try_admit` and `run_with_permit` are the code under test.
struct MinimalHandle;

impl LifecycleHandle for MinimalHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(Vec::new())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    async fn restart(&self, _name: &str) -> Result<(), LifecycleHandleError> {
        Ok(())
    }

    async fn logs(
        &self,
        name: &str,
        _follow: bool,
    ) -> Result<LogChunkStream, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<LifecycleEvent> {
        tokio::sync::broadcast::channel(1).1
    }
}

#[tokio::test]
async fn default_handle_refuses_start_and_stop() {
    let handle = MinimalHandle;

    for (operation, label) in [
        (Operation::Start(StartScope::WithDependents), "start"),
        (Operation::Stop, "stop"),
    ] {
        let permit = OperationPermit::unguarded("job", operation);
        let err = handle
            .run_with_permit(permit)
            .await
            .expect_err("the default handle only restarts");
        assert!(
            matches!(err, LifecycleHandleError::NotSupported(name) if name == label),
            "{label}: got {err:?}"
        );
    }
    let restart = OperationPermit::unguarded("job", Operation::Restart);
    handle
        .run_with_permit(restart)
        .await
        .expect("a restart is delegated");
}
