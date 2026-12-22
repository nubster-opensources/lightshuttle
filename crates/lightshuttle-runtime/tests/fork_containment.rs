//! What a fork does when one of its resources goes wrong on its own.
//!
//! A fork must never leave a process or a container on a port the primary
//! instance may use, and must never leave a dependant wired to a port nobody
//! holds any more. Every case here is also run on the primary instance, which
//! keeps the behaviour it had before forks existed.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    InstanceKey, InstanceScope, LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle,
    ResourceStatus,
};

const WEB_AND_API: &str = r#"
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
"#;

const DB_AND_DEPENDANTS: &str = r#"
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
  api:
    container:
      image: alpine
      depends_on: [db]
      env:
        DB_PORT: "${resources.db.port}"
"#;

const RESERVED_FOR_WEB: u16 = 41873;
const PUBLISHED_BY_THE_DAEMON: u16 = 49153;

fn fork_scope() -> InstanceScope {
    let key = InstanceKey::parse("k").expect("valid key");
    InstanceScope::keyed("shop", key, PathBuf::from("/w"))
}

fn fork_plan(yaml: &str) -> LifecyclePlan {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    LifecyclePlan::from_manifest_in(&manifest, fork_scope()).expect("plan builds")
}

fn primary_plan(yaml: &str) -> LifecyclePlan {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    LifecyclePlan::from_manifest(&manifest).expect("plan builds")
}

async fn started(
    plan: LifecyclePlan,
    runtime: MockRuntime,
) -> (
    Arc<LifecycleManager<MockRuntime>>,
    ManagerHandle<MockRuntime>,
) {
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    manager.start_all().await.expect("start_all succeeds");
    let handle = ManagerHandle::new(Arc::clone(&manager));
    (manager, handle)
}

async fn status_of(handle: &ManagerHandle<MockRuntime>, name: &str) -> ResourceStatus {
    handle.get(name).await.expect("resource is known").status
}

async fn wait_until_failed(handle: &ManagerHandle<MockRuntime>, name: &str) {
    let failed = async {
        while status_of(handle, name).await != ResourceStatus::Failed {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), failed)
        .await
        .unwrap_or_else(|_| panic!("`{name}` never failed"));
}

fn stops_of(observer: &MockRuntime, name: &str) -> usize {
    observer
        .stopped_resources()
        .iter()
        .filter(|stopped| stopped.as_str() == name)
        .count()
}

/// A fork dependency that ends on its own frees its host port: whatever still
/// runs wired to it would talk to the next program that gets the port.
mod a_dependency_that_ends_on_its_own {
    use super::*;

    #[tokio::test]
    async fn fails_every_dependant_of_a_fork() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        let observer = runtime.clone();
        let (_manager, handle) = started(fork_plan(DB_AND_DEPENDANTS), runtime).await;

        observer.exit_with("shop.k_db", Some(1));

        for dependant in ["worker", "api"] {
            wait_until_failed(&handle, dependant).await;
            let reason = handle
                .get(dependant)
                .await
                .expect("dependant is known")
                .last_error
                .unwrap_or_default();
            assert!(
                reason.contains("dependency `db`"),
                "`{dependant}` names the dependency that ended: {reason}"
            );
        }
        assert!(stops_of(&observer, "shop.k_worker") >= 1);
        assert!(stops_of(&observer, "shop.k_api") >= 1);
    }

    #[tokio::test]
    async fn fails_the_dependant_of_a_fork_process() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (_manager, handle) = started(fork_plan(WEB_AND_API), runtime).await;

        observer.exit_with("shop.k_web", Some(0));

        wait_until_failed(&handle, "api").await;
    }

    #[tokio::test]
    async fn leaves_the_dependants_of_the_primary_alone() {
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (_manager, handle) = started(primary_plan(WEB_AND_API), runtime).await;

        observer.exit_with("shop_web", Some(1));
        wait_until_failed(&handle, "web").await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_ne!(
            status_of(&handle, "api").await,
            ResourceStatus::Failed,
            "the primary behaves as it always did"
        );
        assert_eq!(stops_of(&observer, "shop_api"), 0);
    }
}

/// A fork process that does not come up on its reserved port must not be left
/// running: it may sit on a port of the primary instance.
mod a_process_that_misses_its_reserved_port {
    use super::*;

    #[tokio::test]
    async fn is_stopped_when_it_does_not_listen() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, _handle) = started(fork_plan(WEB_AND_API), runtime).await;
        observer.fail_health_not_listening("shop.k_web", RESERVED_FOR_WEB);

        manager
            .restart_one("web")
            .await
            .expect_err("the process never listens");

        assert_eq!(
            stops_of(&observer, "shop.k_web"),
            2,
            "the run that restarted was stopped as well as the one before it"
        );
    }

    #[tokio::test]
    async fn is_stopped_when_it_ends_on_the_reserved_port() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, handle) = started(fork_plan(WEB_AND_API), runtime).await;
        observer.fail_health_exited_on_reserved_port("shop.k_web", RESERVED_FOR_WEB, Some(1));

        manager
            .restart_one("web")
            .await
            .expect_err("the process ends on its port");

        assert_eq!(stops_of(&observer, "shop.k_web"), 2);
        assert_eq!(
            status_of(&handle, "api").await,
            ResourceStatus::Failed,
            "a dependant must not stay wired to a port nobody holds"
        );
    }

    #[tokio::test]
    async fn the_primary_keeps_a_process_that_runs_elsewhere() {
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (manager, _handle) = started(primary_plan(WEB_AND_API), runtime).await;
        observer.fail_health_not_listening("shop_web", 3000);

        manager
            .restart_one("web")
            .await
            .expect_err("the wait reports it");

        assert_eq!(
            stops_of(&observer, "shop_web"),
            1,
            "only the run replaced by the restart was stopped"
        );
    }
}

/// A fork never publishes a host port the manifest declares.
mod a_declared_host_port {
    use super::*;

    #[tokio::test]
    async fn is_never_reserved_for_a_fork_process() {
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (_manager, _handle) = started(fork_plan(DB_AND_DEPENDANTS), runtime).await;

        let worker = observer
            .started_processes()
            .into_iter()
            .find(|spec| spec.resource == "worker")
            .expect("worker started");
        let expected: BTreeSet<u16> = BTreeSet::from([5173, 5432]);
        assert!(
            expected.is_subset(&worker.avoided_ports),
            "the reservation avoids every declared port: {:?}",
            worker.avoided_ports
        );
    }

    #[tokio::test]
    async fn is_never_asked_of_the_primary() {
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (_manager, _handle) = started(primary_plan(DB_AND_DEPENDANTS), runtime).await;

        assert!(
            observer
                .started_processes()
                .iter()
                .all(|spec| spec.avoided_ports.is_empty()),
            "the primary reserves nothing"
        );
    }

    #[tokio::test]
    async fn stops_a_fork_container_the_daemon_gave_it() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, 5432);
        let observer = runtime.clone();
        let (manager, _events) = LifecycleManager::new(fork_plan(DB_AND_DEPENDANTS), runtime);

        let error = manager
            .start_all()
            .await
            .expect_err("a declared port is refused");

        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(" : ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        assert!(message.contains("db"), "names the resource: {message}");
        assert!(message.contains("5432"), "names the port: {message}");
        assert!(
            stops_of(&observer, "shop.k_db") >= 1,
            "the container is not left running"
        );
    }

    #[tokio::test]
    async fn stops_a_fork_container_on_a_declared_port_without_the_rollback() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        let observer = runtime.clone();
        let (manager, _handle) = started(fork_plan(DB_AND_DEPENDANTS), runtime).await;
        // The daemon now answers with a port the manifest declares.
        observer.publish_nothing_for("shop.k_db");
        observer.publish_port_of("shop.k_db", 5432, 5173);

        manager
            .restart_one("db")
            .await
            .expect_err("the declared port is refused");

        assert_eq!(
            stops_of(&observer, "shop.k_db"),
            2,
            "the container that came back on a declared port was stopped"
        );
    }

    #[tokio::test]
    async fn stops_a_fork_process_reserved_on_a_declared_port() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, _handle) = started(fork_plan(WEB_AND_API), runtime).await;
        observer.publish_nothing_for("shop.k_web");
        observer.publish_port_of("shop.k_web", 3000, 3000);

        manager
            .restart_one("web")
            .await
            .expect_err("the declared port is refused");

        assert_eq!(stops_of(&observer, "shop.k_web"), 2);
    }
}

/// A read-back that fails leaves nothing running behind it.
mod a_failed_read_back {
    use super::*;

    #[tokio::test]
    async fn stops_the_fork_container() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_db", 5432, PUBLISHED_BY_THE_DAEMON);
        let observer = runtime.clone();
        let (manager, _handle) = started(fork_plan(DB_AND_DEPENDANTS), runtime).await;
        observer.publish_nothing_for("shop.k_db");

        manager
            .restart_one("db")
            .await
            .expect_err("no port can be read back");

        assert_eq!(
            stops_of(&observer, "shop.k_db"),
            2,
            "the container whose ports are unknown was stopped"
        );
    }
}

/// The scope a resource is removed under is the one of its instance.
mod removal {
    use super::*;

    #[tokio::test]
    async fn a_fork_teardown_removes_under_the_fork_scope() {
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (manager, _handle) = started(fork_plan(DB_AND_DEPENDANTS), runtime).await;

        manager
            .stop_all(Duration::from_secs(5))
            .await
            .expect("the fork stops");

        let removals = observer.removal_scopes();
        let teardown: Vec<_> = removals
            .iter()
            .filter(|(name, _)| name == "shop.k_db")
            .collect();
        assert!(
            !teardown.is_empty(),
            "the database was removed: {removals:?}"
        );
        assert!(
            removals.iter().all(|(_, scope)| scope == "shop.k"),
            "every removal carries the scope of the fork: {removals:?}"
        );
    }

    #[tokio::test]
    async fn a_primary_teardown_removes_under_the_primary_scope() {
        let runtime = MockRuntime::new();
        let observer = runtime.clone();
        let (manager, _handle) = started(primary_plan(DB_AND_DEPENDANTS), runtime).await;

        manager
            .stop_all(Duration::from_secs(5))
            .await
            .expect("the primary stops");

        let removals = observer.removal_scopes();
        assert!(!removals.is_empty());
        assert!(
            removals.iter().all(|(_, scope)| scope == "shop"),
            "every removal carries the primary scope: {removals:?}"
        );
    }
}

/// Failing the dependants of a fork resource must not wait on a lock the
/// operation that started it already holds.
mod a_start_that_brings_up_a_failing_dependency {
    use super::*;
    use lightshuttle_runtime::{Operation, StartScope};

    #[tokio::test]
    async fn returns_the_failure_instead_of_waiting_on_itself() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, handle) = started(fork_plan(WEB_AND_API), runtime).await;
        let stop = manager
            .try_begin("web", Operation::Stop)
            .expect("stop is admitted");
        manager.run_locked(&stop).await.expect("web and api stop");
        drop(stop);
        observer.fail_health_not_listening("shop.k_web", RESERVED_FOR_WEB);

        // Starting `api` brings `web` up under the same permit, which holds
        // the locks of both.
        let start = manager
            .try_begin("api", Operation::Start(StartScope::ResourceOnly))
            .expect("start is admitted");
        let outcome = tokio::time::timeout(Duration::from_secs(10), manager.run_locked(&start))
            .await
            .expect("the start must not wait on a lock it holds");
        drop(start);

        outcome.expect_err("web never listens on its reserved port");
        assert_eq!(status_of(&handle, "web").await, ResourceStatus::Failed);
        assert_ne!(status_of(&handle, "api").await, ResourceStatus::Running);
    }
}

/// Once a fork resource has ended on its own, its dependants are already
/// failed: nothing holds its old port any more, so a restart takes a new one.
mod a_restart_after_the_resource_ended {
    use super::*;

    #[tokio::test]
    async fn does_not_insist_on_the_port_of_the_run_that_ended() {
        let runtime = MockRuntime::new();
        runtime.publish_port_of("shop.k_web", 3000, RESERVED_FOR_WEB);
        let observer = runtime.clone();
        let (manager, handle) = started(fork_plan(WEB_AND_API), runtime).await;

        observer.exit_with("shop.k_web", Some(1));
        wait_until_failed(&handle, "api").await;
        // Another program takes the port the run that ended let go of.
        observer.hold_host_port(RESERVED_FOR_WEB);

        manager
            .restart_one("web")
            .await
            .expect("the restart reserves a fresh port");
    }
}
