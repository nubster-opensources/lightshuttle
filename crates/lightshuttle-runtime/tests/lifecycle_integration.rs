//! Integration test for the lifecycle manager against a real Docker
//! daemon. Requires `docker info` to succeed; run with
//! `cargo test --test lifecycle_integration -- --ignored`.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{
    DockerRuntime, LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, Operation,
    ResourceRuntime, ResourceStatus, StartScope,
};

const STACK: &str = r#"
project:
  name: lightshuttle_it
resources:
  alpine:
    container:
      image: alpine:3.20
      command: ["sh", "-c", "sleep 60"]
"#;

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn start_and_stop_a_real_stack() {
    let manifest = Manifest::parse(STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");

    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager
        .start_all()
        .await
        .expect("alpine container should boot");

    manager
        .stop_all(Duration::from_secs(3))
        .await
        .expect("alpine container should stop cleanly");
}

const MANUAL_STACK: &str = r#"
project:
  name: lightshuttle_it_manual
resources:
  job:
    container:
      image: alpine:3.20
      start: manual
      command: ["sh", "-c", "exit 0"]
"#;

async fn wait_for_status(
    handle: &ManagerHandle<DockerRuntime>,
    resource: &str,
    expected: ResourceStatus,
) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let view = handle.get(resource).await.expect("resource exists");
            if view.status == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("`{resource}` never reached {expected:?}"));
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn manual_resource_ends_on_its_own_and_starts_again_on_a_real_daemon() {
    let manifest = Manifest::parse(MANUAL_STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    runtime
        .remove("lightshuttle_it_manual_job")
        .await
        .expect("a leftover container of an earlier run is removed");

    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    let handle = ManagerHandle::new(Arc::clone(&manager));
    let start = Operation::Start(StartScope::ResourceOnly);

    manager.start_all().await.expect("start_all boots nothing");
    assert_eq!(
        handle.get("job").await.expect("job exists").status,
        ResourceStatus::Stopped,
        "a manual resource is not started by start_all"
    );

    let permit = manager
        .try_begin("job", start)
        .expect("first start admitted");
    manager
        .run_locked(&permit)
        .await
        .expect("first start succeeds");
    drop(permit);
    wait_for_status(&handle, "job", ResourceStatus::Stopped).await;

    let permit = manager
        .try_begin("job", start)
        .expect("second start admitted");
    let second = manager.run_locked(&permit).await;
    drop(permit);
    let cleanup = manager.stop_all(Duration::from_secs(3)).await;

    second.expect("second start succeeds: no name conflict with the exited container");
    cleanup.expect("the stack is cleaned up");
}
