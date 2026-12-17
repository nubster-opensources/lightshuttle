//! Tests of `LifecycleManager` against an in-memory mock runtime.
//! No Docker daemon required.

use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{LifecycleEvent, LifecycleManager, LifecyclePlan};

fn build_plan(yaml: &str) -> LifecyclePlan {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    LifecyclePlan::from_manifest(&manifest).expect("plan builds")
}

#[tokio::test]
async fn starts_and_stops_independent_resources() {
    let plan = build_plan(
        r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
  api:
    container:
      image: alpine
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.expect("start_all succeeds");
    assert_eq!(observer.started_resources().len(), 2);

    manager
        .stop_all(Duration::from_millis(100))
        .await
        .expect("stop_all succeeds");
    assert_eq!(observer.stopped_resources().len(), 2);
}

#[tokio::test]
async fn respects_dependency_order_on_start() {
    let plan = build_plan(
        r"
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
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.expect("start_all succeeds");
    let order = observer.started_resources();
    let db_idx = order
        .iter()
        .position(|n| n == "app_db")
        .expect("db started");
    let api_idx = order
        .iter()
        .position(|n| n == "app_api")
        .expect("api started");
    assert!(db_idx < api_idx, "db must start before api, got {order:?}");
}

#[tokio::test]
async fn auto_cleanup_on_start_failure() {
    let plan = build_plan(
        r"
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
",
    );
    let runtime = MockRuntime::new();
    runtime.fail_on("app_api");
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    let err = manager
        .start_all()
        .await
        .expect_err("start_all should fail when api fails");
    let err_str = err.to_string();
    assert!(
        err_str.contains("api"),
        "error mentions failing resource, got: {err_str}"
    );

    let stopped = observer.stopped_resources();
    assert!(
        stopped.contains(&"app_db".to_owned()),
        "auto-cleanup should stop db, got: {stopped:?}"
    );
}

#[tokio::test]
async fn stop_all_in_reverse_topological_order() {
    let plan = build_plan(
        r"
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
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.unwrap();
    manager.stop_all(Duration::from_millis(50)).await.unwrap();

    let stopped = observer.stopped_resources();
    let api_idx = stopped
        .iter()
        .position(|n| n == "app_api")
        .expect("api stopped");
    let db_idx = stopped
        .iter()
        .position(|n| n == "app_db")
        .expect("db stopped");
    assert!(
        api_idx < db_idx,
        "api must stop before db (reverse topo), got {stopped:?}"
    );
}

#[tokio::test]
async fn stop_all_removes_every_container() {
    let plan = build_plan(
        r"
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
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.unwrap();
    manager.stop_all(Duration::from_millis(50)).await.unwrap();

    let mut removed = observer.removed_resources();
    removed.sort();
    assert_eq!(
        removed,
        vec!["app_api".to_owned(), "app_db".to_owned()],
        "every managed container must be removed on shutdown, got {removed:?}"
    );
}

#[tokio::test]
async fn stop_all_removes_in_reverse_topological_order() {
    let plan = build_plan(
        r"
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
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.unwrap();
    manager.stop_all(Duration::from_millis(50)).await.unwrap();

    let removed = observer.removed_resources();
    let api_idx = removed
        .iter()
        .position(|n| n == "app_api")
        .expect("api removed");
    let db_idx = removed
        .iter()
        .position(|n| n == "app_db")
        .expect("db removed");
    assert!(
        api_idx < db_idx,
        "api must be removed before db (reverse topo), got {removed:?}"
    );
}

#[tokio::test]
async fn emits_lifecycle_events() {
    let plan = build_plan(
        r"
project:
  name: app
resources:
  cache:
    redis:
      version: '7'
",
    );
    let runtime = MockRuntime::new();
    let (manager, mut events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.unwrap();
    manager.stop_all(Duration::from_millis(50)).await.unwrap();

    let mut kinds = Vec::new();
    while let Ok(event) = events.try_recv() {
        kinds.push(match event {
            LifecycleEvent::ResourceStarted { .. } => "started",
            LifecycleEvent::ResourceHealthy { .. } => "healthy",
            LifecycleEvent::ResourceFailed { .. } => "failed",
            LifecycleEvent::ResourceStopped { .. } => "stopped",
            LifecycleEvent::StackStarted => "stack_started",
            LifecycleEvent::StackStopping => "stack_stopping",
            LifecycleEvent::StackStopped => "stack_stopped",
        });
    }
    assert!(kinds.contains(&"started"), "got: {kinds:?}");
    assert!(kinds.contains(&"healthy"), "got: {kinds:?}");
    assert!(kinds.contains(&"stack_started"), "got: {kinds:?}");
    assert!(kinds.contains(&"stopped"), "got: {kinds:?}");
    assert!(kinds.contains(&"stack_stopped"), "got: {kinds:?}");
}

#[tokio::test]
async fn resolves_dependency_outputs_in_env() {
    let plan = build_plan(
        r"
project:
  name: app
resources:
  api_db:
    postgres:
      version: '16'
  api:
    container:
      image: alpine
      env:
        DATABASE_URL: ${resources.api_db.url}
      depends_on: [api_db]
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.expect("start_all succeeds");
    let specs = observer.started_specs();
    let api_spec = specs
        .iter()
        .find(|s| s.name == "app_api")
        .expect("api spec captured");
    let url = api_spec
        .env
        .get("DATABASE_URL")
        .expect("DATABASE_URL env present");
    assert!(
        url.starts_with("postgres://"),
        "DATABASE_URL should be resolved to a real url, got `{url}`"
    );
    assert!(
        url.contains("@api_db:5432/api_db"),
        "DATABASE_URL should point at the db host/db, got `{url}`"
    );
}

#[tokio::test]
async fn auto_injects_lsh_env_vars() {
    let plan = build_plan(
        r"
project:
  name: app
resources:
  api_db:
    postgres:
      version: '16'
  api:
    container:
      image: alpine
      depends_on: [api_db]
",
    );
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.expect("start_all succeeds");
    let specs = observer.started_specs();
    let api_spec = specs
        .iter()
        .find(|s| s.name == "app_api")
        .expect("api spec captured");

    assert_eq!(
        api_spec.env.get("LSH_API_DB_HOST").map(String::as_str),
        Some("api_db")
    );
    assert_eq!(
        api_spec.env.get("LSH_API_DB_PORT").map(String::as_str),
        Some("5432")
    );
    assert_eq!(
        api_spec.env.get("LSH_API_DB_DATABASE").map(String::as_str),
        Some("api_db")
    );
    assert!(api_spec.env.contains_key("LSH_API_DB_URL"));
    assert!(api_spec.env.contains_key("LSH_API_DB_PASSWORD"));
}

/// A fork of `shop` whose database is declared on the primary's port 5432, and
/// two dependants that read it: a native process and a container.
const FORK_WITH_DEPENDANTS: &str = r#"
project:
  name: shop
resources:
  db:
    postgres:
      version: '16'
      password: secret
      port: 5432
  worker:
    process:
      command: ["node", "worker.js"]
      port: 5173
      depends_on: [db]
      env:
        DB_PORT: "${resources.db.port}"
        DB_HOST: "${resources.db.host}"
        DB_URL: "${resources.db.url}"
  api:
    container:
      image: alpine
      depends_on: [db]
      env:
        DB_PORT: "${resources.db.port}"
        DB_HOST: "${resources.db.host}"
"#;

const PUBLISHED_BY_THE_DAEMON: u16 = 49153;

fn fork_plan(yaml: &str) -> LifecyclePlan {
    use lightshuttle_runtime::{InstanceKey, InstanceScope};

    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let key = InstanceKey::parse("k").expect("valid key");
    let scope = InstanceScope::keyed("shop", key, std::path::PathBuf::from("/w"));
    LifecyclePlan::from_manifest_in(&manifest, scope).expect("plan builds")
}

async fn wait_for_dependants(observer: &MockRuntime) {
    let started = async {
        loop {
            if !observer.started_processes().is_empty() && observer.started_specs().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), started)
        .await
        .expect("every dependant started");
}

#[tokio::test]
async fn a_fork_process_reads_the_real_published_port_of_its_database() {
    let runtime = MockRuntime::new();
    runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);

    manager.start_all().await.expect("start_all succeeds");
    wait_for_dependants(&observer).await;

    let processes = observer.started_processes();
    let worker = processes
        .iter()
        .find(|spec| spec.resource == "worker")
        .expect("worker started");
    assert_eq!(worker.env["DB_PORT"], "49153");
    assert_eq!(worker.env["LSH_DB_PORT"], "49153");
    assert_eq!(worker.env["DB_HOST"], "127.0.0.1");
    assert!(
        worker.env["DB_URL"].contains("127.0.0.1:49153"),
        "the url must carry the published port, got {}",
        worker.env["DB_URL"]
    );
    assert!(
        worker.env["LSH_DB_URL"].contains("127.0.0.1:49153"),
        "the injected url must carry the published port, got {}",
        worker.env["LSH_DB_URL"]
    );
}

/// The safety property: the declared port is the primary's, and a fork process
/// that received it would talk to the primary's database.
#[tokio::test]
async fn a_fork_process_never_sees_the_declared_port_anywhere_in_its_environment() {
    let runtime = MockRuntime::new();
    runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);

    manager.start_all().await.expect("start_all succeeds");
    wait_for_dependants(&observer).await;

    let processes = observer.started_processes();
    let worker = processes
        .iter()
        .find(|spec| spec.resource == "worker")
        .expect("worker started");
    for (key, value) in &worker.env {
        assert!(
            !value.contains("5432"),
            "`{key}` must not carry the declared port, got `{value}`"
        );
        assert!(
            !value.contains(":0/") && value != "0",
            "`{key}` must not carry a zero port, got `{value}`"
        );
    }
}

#[tokio::test]
async fn a_fork_container_keeps_reaching_its_database_on_the_container_port() {
    let runtime = MockRuntime::new();
    runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);

    manager.start_all().await.expect("start_all succeeds");
    wait_for_dependants(&observer).await;

    let specs = observer.started_specs();
    let api = specs
        .iter()
        .find(|spec| spec.resource == "api")
        .expect("api started");
    assert_eq!(api.env["DB_HOST"], "db");
    assert_eq!(api.env["DB_PORT"], "5432");
}

#[tokio::test]
async fn the_primary_never_reads_ports_back() {
    let manifest = Manifest::parse(FORK_WITH_DEPENDANTS).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.expect("start_all succeeds");
    wait_for_dependants(&observer).await;

    assert_eq!(observer.published_ports_calls(), 0);
    let processes = observer.started_processes();
    let worker = processes
        .iter()
        .find(|spec| spec.resource == "worker")
        .expect("worker started");
    assert_eq!(worker.env["DB_PORT"], "5432");
}

#[tokio::test]
async fn a_missing_mapping_is_an_error_naming_the_resource_and_the_port() {
    let runtime = MockRuntime::new();
    runtime.publish_nothing_for("shop.k_db");
    let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);

    let error = manager
        .start_all()
        .await
        .expect_err("a port that was not published fails the start");

    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        message.push_str(" : ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    assert!(message.contains("db"), "names the resource: {message}");
    assert!(message.contains("5432"), "names the port: {message}");
}

#[tokio::test]
async fn a_fork_process_reads_the_real_published_port_of_a_container() {
    let yaml = r#"
project:
  name: shop
resources:
  web:
    container:
      image: alpine
      ports: ["8080:80"]
  worker:
    process:
      command: ["node", "worker.js"]
      port: 5173
      depends_on: [web]
      env:
        WEB_PORT: "${resources.web.port}"
"#;
    let runtime = MockRuntime::new();
    runtime.publish_port_of("shop.k_web", 80, 50001);
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(fork_plan(yaml), runtime);

    manager.start_all().await.expect("start_all succeeds");
    let started = async {
        while observer.started_processes().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), started)
        .await
        .expect("worker started");

    let processes = observer.started_processes();
    let worker = &processes[0];
    assert_eq!(worker.env["WEB_PORT"], "50001");
    assert_eq!(worker.env["LSH_WEB_PORT"], "50001");
}

/// Two processes of a fork, the second reading the first. The declared port
/// of `web` belongs to the primary's `web`.
const FORK_PROCESS_TO_PROCESS: &str = r#"
project:
  name: shop
resources:
  web:
    process:
      command: ["node", "web.js"]
      port: 3000
  api:
    process:
      command: ["node", "api.js"]
      depends_on: [web]
      env:
        WEB_PORT: "${resources.web.port}"
        WEB_HOST: "${resources.web.host}"
"#;

const RESERVED_FOR_WEB: u16 = 41873;

async fn wait_for_processes(observer: &MockRuntime, count: usize) {
    let started = async {
        while observer.started_processes().len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), started)
        .await
        .expect("every process started");
}

/// The safety property: a fork process that depends on another fork process
/// must reach the reserved port, never the declared one, which is the
/// primary's.
#[tokio::test]
async fn a_fork_process_reads_the_reserved_port_of_another_fork_process() {
    let runtime = MockRuntime::new();
    runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(fork_plan(FORK_PROCESS_TO_PROCESS), runtime);

    manager.start_all().await.expect("start_all succeeds");
    wait_for_processes(&observer, 2).await;

    let processes = observer.started_processes();
    let api = processes
        .iter()
        .find(|spec| spec.resource == "api")
        .expect("api started");
    assert_eq!(api.env["WEB_PORT"], RESERVED_FOR_WEB.to_string());
    assert_eq!(api.env["LSH_WEB_PORT"], RESERVED_FOR_WEB.to_string());
    for (key, value) in &api.env {
        assert!(
            !value.contains("3000"),
            "`{key}` must not carry the declared port, got `{value}`"
        );
    }
}

#[tokio::test]
async fn a_fork_process_that_reserved_no_port_fails_the_start_naming_it() {
    let runtime = MockRuntime::new();
    runtime.publish_nothing_for("shop.k_web");
    let (manager, _events) = LifecycleManager::new(fork_plan(FORK_PROCESS_TO_PROCESS), runtime);

    let error = manager
        .start_all()
        .await
        .expect_err("a process without a reserved port fails the start");

    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        message.push_str(" : ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    assert!(message.contains("web"), "names the resource: {message}");
    assert!(message.contains("3000"), "names the port: {message}");
}

#[tokio::test]
async fn the_primary_process_dependant_keeps_the_declared_port_and_reads_nothing_back() {
    let manifest = Manifest::parse(FORK_PROCESS_TO_PROCESS).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, _events) = LifecycleManager::new(plan, runtime);

    manager.start_all().await.expect("start_all succeeds");
    wait_for_processes(&observer, 2).await;

    assert_eq!(observer.published_ports_calls(), 0);
    let processes = observer.started_processes();
    let api = processes
        .iter()
        .find(|spec| spec.resource == "api")
        .expect("api started");
    assert_eq!(api.env["WEB_PORT"], "3000");
}

/// What a fork's resources do when one of them is restarted.
///
/// The dependants of a restarted resource keep running and keep the port they
/// read when they started, so the resource must come back on that very port.
mod restart {
    use std::sync::Arc;

    use lightshuttle_runtime::{
        LifecycleHandle, ManagerHandle, Operation, ResourceStatus, StartScope,
    };

    use super::*;

    async fn started_fork(
        yaml: &str,
        runtime: MockRuntime,
    ) -> (
        Arc<LifecycleManager<MockRuntime>>,
        ManagerHandle<MockRuntime>,
    ) {
        let (manager, _events) = LifecycleManager::new(fork_plan(yaml), runtime);
        let manager = Arc::new(manager);
        manager.start_all().await.expect("start_all succeeds");
        let handle = ManagerHandle::new(Arc::clone(&manager));
        (manager, handle)
    }

    #[tokio::test]
    async fn a_restarted_fork_container_keeps_its_host_port() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        let observer = runtime.clone();
        let (manager, _handle) = started_fork(FORK_WITH_DEPENDANTS, runtime).await;

        manager.restart_one("db").await.expect("the restart works");

        let specs = observer.started_specs();
        let starts: Vec<_> = specs.iter().filter(|spec| spec.resource == "db").collect();
        assert_eq!(starts.len(), 2, "the container was recreated");
        assert_eq!(
            starts[0].ports[0].host_port, 0,
            "the first start asks for any"
        );
        assert_eq!(
            starts[1].ports[0].host_port, PUBLISHED_BY_THE_DAEMON,
            "the recreated container asks for the port its dependants hold"
        );

        manager
            .restart_one("worker")
            .await
            .expect("the dependant restarts");
        let processes = observer.started_processes();
        let worker = processes
            .iter()
            .rfind(|spec| spec.resource == "worker")
            .expect("worker started");
        assert_eq!(worker.env["DB_PORT"], PUBLISHED_BY_THE_DAEMON.to_string());
    }

    #[tokio::test]
    async fn a_restarted_fork_process_keeps_its_reserved_port() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, _handle) = started_fork(FORK_PROCESS_TO_PROCESS, runtime).await;

        manager.restart_one("web").await.expect("the restart works");

        let processes = observer.started_processes();
        let starts: Vec<_> = processes
            .iter()
            .filter(|spec| spec.resource == "web")
            .collect();
        assert_eq!(starts.len(), 2);
        assert_eq!(
            starts[0].pinned_port, None,
            "the first start reserves a port"
        );
        assert_eq!(
            starts[1].pinned_port,
            Some(RESERVED_FOR_WEB),
            "the restart reserves exactly the port its dependants hold"
        );

        manager
            .restart_one("api")
            .await
            .expect("the dependant restarts");
        let api = observer
            .started_processes()
            .into_iter()
            .rfind(|spec| spec.resource == "api")
            .expect("api started");
        assert_eq!(api.env["WEB_PORT"], RESERVED_FOR_WEB.to_string());
    }

    #[tokio::test]
    async fn a_restart_that_loses_its_port_stops_the_dependants() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        let observer = runtime.clone();
        let (manager, handle) = started_fork(FORK_WITH_DEPENDANTS, runtime).await;
        observer.hold_host_port(PUBLISHED_BY_THE_DAEMON);

        let error = manager
            .restart_one("db")
            .await
            .expect_err("the port is gone, so is the restart");

        assert!(error.to_string().contains("db"), "{error}");
        for dependant in ["worker", "api"] {
            let view = handle.get(dependant).await.expect("dependant is known");
            assert_eq!(
                view.status,
                ResourceStatus::Failed,
                "`{dependant}` must not stay wired to a port another instance may get"
            );
            let reason = view.last_error.unwrap_or_default();
            assert!(
                reason.contains("dependency `db` failed"),
                "`{dependant}` names the dependency that failed: {reason}"
            );
        }
        let stopped = observer.stopped_resources();
        assert!(stopped.contains(&"shop.k_worker".to_owned()), "{stopped:?}");
        assert!(stopped.contains(&"shop.k_api".to_owned()), "{stopped:?}");
    }

    #[tokio::test]
    async fn a_restart_that_loses_a_process_port_stops_the_dependants() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, handle) = started_fork(FORK_PROCESS_TO_PROCESS, runtime).await;
        observer.hold_host_port(RESERVED_FOR_WEB);

        manager
            .restart_one("web")
            .await
            .expect_err("the reserved port is gone, so is the restart");

        let view = handle.get("api").await.expect("api is known");
        assert_eq!(view.status, ResourceStatus::Failed);
    }

    /// A dependant started by a boot task holds no lock and may have rendered
    /// the old port already. It must end failed and never reach running.
    #[tokio::test]
    async fn a_restart_that_loses_its_port_fails_a_dependant_that_is_still_starting() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        runtime.delay_start_of("shop.k_api", Duration::from_millis(1500));
        let observer = runtime.clone();
        let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);
        let manager = Arc::new(manager);
        let handle = ManagerHandle::new(Arc::clone(&manager));
        let boot = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.start_all().await })
        };
        let in_flight = async {
            loop {
                let api = handle.get("api").await.expect("api is known");
                let db = handle.get("db").await.expect("db is known");
                if api.status == ResourceStatus::Starting && db.healthy {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), in_flight)
            .await
            .expect("api is held in starting while db is healthy");
        observer.hold_host_port(PUBLISHED_BY_THE_DAEMON);

        let sampler = {
            let handle = handle.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                for _ in 0..400 {
                    if let Ok(view) = handle.get("api").await {
                        seen.push(view.status);
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                seen
            })
        };
        manager
            .restart_one("db")
            .await
            .expect_err("the port is gone, so is the restart");
        let _ = boot.await.expect("the boot task joins");
        let seen = sampler.await.expect("the sampler joins");

        let first_failed = seen
            .iter()
            .position(|status| *status == ResourceStatus::Failed)
            .expect("api is observed failed");
        assert!(
            seen[first_failed..]
                .iter()
                .all(|status| *status != ResourceStatus::Running),
            "api must never run again once it failed: {seen:?}"
        );
        let view = handle.get("api").await.expect("api is known");
        assert_ne!(view.status, ResourceStatus::Running, "{view:?}");
        assert_eq!(view.status, ResourceStatus::Failed, "{view:?}");
        assert!(
            view.last_error
                .unwrap_or_default()
                .contains("dependency `db` failed"),
        );
    }

    /// Samples the status of `name` every few milliseconds for `ticks` ticks.
    fn sample_status(
        handle: &ManagerHandle<MockRuntime>,
        name: &'static str,
        ticks: u32,
    ) -> tokio::task::JoinHandle<Vec<(ResourceStatus, bool)>> {
        let handle = handle.clone();
        tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..ticks {
                if let Ok(view) = handle.get(name).await {
                    seen.push((view.status, view.healthy));
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            seen
        })
    }

    /// A dependant already running, still inside its boot health wait, must
    /// not turn healthy over the failure, nor roll the stack back.
    #[tokio::test]
    async fn a_restart_that_loses_its_port_fails_a_dependant_inside_its_health_wait() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        runtime.healthy_after_of("shop.k_api", Duration::from_millis(1500));
        let observer = runtime.clone();
        let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);
        let manager = Arc::new(manager);
        let handle = ManagerHandle::new(Arc::clone(&manager));
        let boot = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.start_all().await })
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let api = handle.get("api").await.expect("api is known");
                let db = handle.get("db").await.expect("db is known");
                if api.status == ResourceStatus::Running && db.healthy {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("api waits for its health while db is healthy");
        observer.hold_host_port(PUBLISHED_BY_THE_DAEMON);

        let sampler = sample_status(&handle, "api", 500);
        manager
            .restart_one("db")
            .await
            .expect_err("the port is gone, so is the restart");
        let booted = boot.await.expect("the boot task joins");
        let seen = sampler.await.expect("the sampler joins");

        assert!(
            booted.is_ok(),
            "the dependant's failure must not roll the stack back: {booted:?}"
        );
        assert!(
            seen.iter().all(|(_, is_healthy)| !is_healthy),
            "api must never turn healthy: {seen:?}"
        );
        let view = handle.get("api").await.expect("api is known");
        assert_eq!(view.status, ResourceStatus::Failed, "{view:?}");
        assert!(view.addresses.is_empty(), "{view:?}");
        assert!(view.started_at.is_none(), "{view:?}");
    }

    /// A new start of the dependant must not revive the abandoned one.
    #[tokio::test]
    async fn a_newer_start_does_not_let_an_abandoned_start_through() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        runtime.delay_start_of("shop.k_api", Duration::from_millis(800));
        let observer = runtime.clone();
        let (manager, _events) = LifecycleManager::new(fork_plan(FORK_WITH_DEPENDANTS), runtime);
        let manager = Arc::new(manager);
        let handle = ManagerHandle::new(Arc::clone(&manager));
        let boot = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.start_all().await })
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let api = handle.get("api").await.expect("api is known");
                let db = handle.get("db").await.expect("db is known");
                if api.status == ResourceStatus::Starting && db.healthy {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("api is held in starting while db is healthy");
        observer.hold_host_port(PUBLISHED_BY_THE_DAEMON);
        manager
            .restart_one("db")
            .await
            .expect_err("the port is gone, so is the restart");

        let sampler = sample_status(&handle, "api", 300);
        let permit = manager
            .try_begin("api", Operation::Start(StartScope::ResourceOnly))
            .expect("a failed dependant accepts a start");
        let _ = manager.run_locked(&permit).await;
        drop(permit);
        let _ = boot.await.expect("the boot task joins");
        let seen = sampler.await.expect("the sampler joins");

        assert!(
            seen.iter()
                .all(|(status, _)| *status != ResourceStatus::Running),
            "the abandoned start must not run: {seen:?}"
        );
    }

    #[tokio::test]
    async fn the_primary_restart_is_unchanged() {
        let manifest = Manifest::parse(FORK_WITH_DEPENDANTS).expect("manifest parses");
        let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (manager, _events) = LifecycleManager::new(plan, runtime);
        manager.start_all().await.expect("start_all succeeds");

        manager.restart_one("db").await.expect("the restart works");

        let specs = observer.started_specs();
        for start in specs.iter().filter(|spec| spec.resource == "db") {
            assert_eq!(
                start.ports[0].host_port, 5432,
                "the primary publishes what it declared, before and after"
            );
        }
        assert_eq!(
            observer.published_ports_calls(),
            0,
            "the primary reads nothing back"
        );
        assert!(
            observer
                .started_processes()
                .iter()
                .all(|spec| spec.pinned_port.is_none()),
            "the primary pins nothing"
        );
    }
}
