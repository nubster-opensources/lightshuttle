//! Integration test for the lifecycle manager against a real Docker
//! daemon. Requires `docker info` to succeed; run with
//! `cargo test --test lifecycle_integration -- --ignored`.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::{
    DockerRuntime, InstanceScope, LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle,
    Operation, ResourceRuntime, ResourceStatus, StartScope,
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
        .remove(
            "lightshuttle_it_manual_job",
            &InstanceScope::primary("lightshuttle_it_manual"),
        )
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

const GENERATED_PASSWORD_STACK: &str = r#"
project:
  name: lightshuttle_it_genpw
resources:
  db:
    postgres:
      version: "16"
      port: 15432
  probe:
    container:
      image: postgres:16-alpine
      depends_on: [db]
      command: ["sh", "-c", "for i in 1 2 3 4 5 6 7 8 9 10; do psql \"$DATABASE_URL\" -c 'select 1' >/dev/null 2>&1 && echo AUTH_OK && sleep 3600; sleep 1; done; echo AUTH_FAIL; sleep 3600"]
      env:
        DATABASE_URL: "${resources.db.url}"
"#;

/// Stops the stack when dropped, so a failed assertion never leaves
/// containers behind.
struct StackGuard {
    manager: Arc<LifecycleManager<DockerRuntime>>,
}

impl Drop for StackGuard {
    fn drop(&mut self) {
        let manager = Arc::clone(&self.manager);
        let _ = std::thread::spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                let _ = runtime.block_on(manager.stop_all(Duration::from_secs(3)));
            }
        })
        .join();
    }
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn generated_postgres_password_authenticates_its_dependent_on_a_real_daemon() {
    use futures::StreamExt;
    use lightshuttle_runtime::ResourceId;

    let manifest = Manifest::parse(GENERATED_PASSWORD_STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    for leftover in ["lightshuttle_it_genpw_probe", "lightshuttle_it_genpw_db"] {
        runtime
            .remove(leftover, &InstanceScope::primary("lightshuttle_it_genpw"))
            .await
            .expect("a leftover container of an earlier run is removed");
    }
    let observer = DockerRuntime::connect().expect("Docker daemon reachable");

    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    let _guard = StackGuard {
        manager: Arc::clone(&manager),
    };
    manager.start_all().await.expect("the stack must start");

    let probe = ResourceId::new("lightshuttle_it_genpw_probe");
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let mut text = String::new();
            if let Ok(mut stream) = observer.logs(&probe, false).await {
                while let Some(Ok(chunk)) = stream.next().await {
                    text.push_str(&String::from_utf8_lossy(&chunk.bytes));
                }
            }
            if text.contains("AUTH_OK") {
                return;
            }
            assert!(
                !text.contains("AUTH_FAIL"),
                "the dependent could not authenticate against the database"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the dependent never authenticated before the deadline");
}

const RESTART_PASSWORD_STACK: &str = r#"
project:
  name: lightshuttle_it_restartpw
resources:
  db:
    postgres:
      version: "16"
      port: 15433
  api:
    container:
      image: postgres:16-alpine
      depends_on: [db]
      command: ["sh", "-c", "while true; do if psql \"$DATABASE_URL\" -c 'select 1' >/dev/null 2>&1; then echo AUTH_OK; else echo AUTH_FAIL; fi; sleep 1; done"]
      env:
        DATABASE_URL: "${resources.db.url}"
"#;

/// The last line `api` printed, or an empty string.
async fn last_log_line(observer: &DockerRuntime, id: &lightshuttle_runtime::ResourceId) -> String {
    use futures::StreamExt;

    let mut text = String::new();
    if let Ok(mut stream) = observer.logs(id, false).await {
        while let Some(Ok(chunk)) = stream.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.bytes));
        }
    }
    text.lines().last().unwrap_or_default().trim().to_owned()
}

#[tokio::test]
#[ignore = "requires a running Docker daemon"]
async fn restarted_postgres_still_authenticates_its_dependent_on_a_real_daemon() {
    use lightshuttle_runtime::ResourceId;

    let manifest = Manifest::parse(RESTART_PASSWORD_STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = DockerRuntime::connect().expect("Docker daemon reachable");
    for leftover in [
        "lightshuttle_it_restartpw_api",
        "lightshuttle_it_restartpw_db",
    ] {
        runtime
            .remove(
                leftover,
                &InstanceScope::primary("lightshuttle_it_restartpw"),
            )
            .await
            .expect("a leftover container of an earlier run is removed");
    }
    let observer = DockerRuntime::connect().expect("Docker daemon reachable");

    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    let _guard = StackGuard {
        manager: Arc::clone(&manager),
    };
    manager.start_all().await.expect("the stack must start");
    let api = ResourceId::new("lightshuttle_it_restartpw_api");

    tokio::time::timeout(Duration::from_secs(60), async {
        while last_log_line(&observer, &api).await != "AUTH_OK" {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the dependent never authenticated before the restart");

    manager
        .restart_one("db")
        .await
        .expect("the database restarts");
    tokio::time::sleep(Duration::from_secs(5)).await;

    tokio::time::timeout(Duration::from_secs(60), async {
        while last_log_line(&observer, &api).await != "AUTH_OK" {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the running dependent no longer authenticates after the database restart");
}
