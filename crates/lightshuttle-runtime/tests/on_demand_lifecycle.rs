//! Start, Stop and Restart of on-demand resources, driven through the
//! in-memory `MockRuntime` testkit.
//!
//! Container names are `<project>_<resource>`; the helpers below strip the
//! project so the assertions read as resource names.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleEvent, LifecycleHandle, LifecycleManager, LifecyclePlan,
    ManagerHandle, Operation, ResourceStatus, StartScope,
};
use tokio::sync::broadcast;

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
      env:
        DATABASE_URL: '${resources.postgres.url}'
  job:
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

/// A manual chain: `first`, then `second`, then `third`.
const MANUAL_CHAIN: &str = r"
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
  third:
    container:
      image: alpine
      start: manual
      depends_on: [second]
";

struct Fixture {
    manager: Arc<LifecycleManager<MockRuntime>>,
    handle: ManagerHandle<MockRuntime>,
    runtime: MockRuntime,
    events: broadcast::Receiver<LifecycleEvent>,
}

fn fixture(yaml: &str) -> Fixture {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = MockRuntime::new();
    let observer = runtime.clone();
    let (manager, events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    Fixture {
        handle: ManagerHandle::new(Arc::clone(&manager)),
        manager,
        runtime: observer,
        events,
    }
}

impl Fixture {
    async fn booted(yaml: &str) -> Self {
        let fixture = fixture(yaml);
        fixture
            .manager
            .start_all()
            .await
            .expect("start_all succeeds");
        fixture
    }

    async fn run(&self, resource: &str, operation: Operation) -> Result<(), LifecycleError> {
        let permit = self.manager.try_begin(resource, operation)?;
        let outcome = self.manager.run_locked(&permit).await;
        drop(permit);
        outcome
    }

    async fn status(&self, resource: &str) -> ResourceStatus {
        self.handle
            .get(resource)
            .await
            .expect("resource exists")
            .status
    }

    fn started(&self) -> Vec<String> {
        strip_project(self.runtime.started_resources())
    }

    fn stopped(&self) -> Vec<String> {
        strip_project(self.runtime.stopped_resources())
    }
}

fn strip_project(names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        .map(|name| name.strip_prefix("app_").unwrap_or(&name).to_owned())
        .collect()
}

fn drain(events: &mut broadcast::Receiver<LifecycleEvent>) -> Vec<LifecycleEvent> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        out.push(event);
    }
    out
}

const WITH_DEPENDENTS: Operation = Operation::Start(StartScope::WithDependents);
const RESOURCE_ONLY: Operation = Operation::Start(StartScope::ResourceOnly);

#[tokio::test]
async fn manual_resource_is_not_started_by_up_and_stack_started_fires() {
    let mut fixture = fixture(DATABASE_STACK);

    fixture
        .manager
        .start_all()
        .await
        .expect("start_all succeeds");

    assert_eq!(fixture.started(), vec!["postgres", "api"]);
    assert_eq!(fixture.status("job").await, ResourceStatus::Stopped);
    let events = drain(&mut fixture.events);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LifecycleEvent::StackStarted)),
        "StackStarted must fire without waiting for manual resources, got {events:?}"
    );
}

#[tokio::test]
async fn start_then_stop_walks_the_statuses() {
    let mut fixture = Fixture::booted(DATABASE_STACK).await;
    assert_eq!(fixture.status("job").await, ResourceStatus::Stopped);
    let _ = drain(&mut fixture.events);

    fixture
        .run("job", RESOURCE_ONLY)
        .await
        .expect("start succeeds");
    assert_eq!(fixture.status("job").await, ResourceStatus::Running);
    let after_start = drain(&mut fixture.events);
    let started = after_start
        .iter()
        .position(|e| matches!(e, LifecycleEvent::ResourceStarted { name, .. } if name == "job"))
        .expect("job started event");
    let healthy = after_start
        .iter()
        .position(|e| matches!(e, LifecycleEvent::ResourceHealthy { name } if name == "job"))
        .expect("job healthy event");
    assert!(started < healthy, "got {after_start:?}");

    fixture
        .run("job", Operation::Stop)
        .await
        .expect("stop succeeds");
    assert_eq!(fixture.status("job").await, ResourceStatus::Stopped);
    let after_stop = drain(&mut fixture.events);
    assert!(
        after_stop
            .iter()
            .any(|e| matches!(e, LifecycleEvent::ResourceStopped { name } if name == "job")),
        "got {after_stop:?}"
    );
}

#[tokio::test]
async fn stop_postgres_stops_running_dependents_in_reverse_order_first() {
    let fixture = Fixture::booted(DATABASE_STACK).await;
    fixture.run("job", RESOURCE_ONLY).await.expect("job starts");

    fixture
        .run("postgres", Operation::Stop)
        .await
        .expect("stop succeeds");

    let stopped = fixture.stopped();
    assert_eq!(stopped.len(), 3, "got {stopped:?}");
    assert_eq!(
        stopped[2], "postgres",
        "the dependency stops last: {stopped:?}"
    );
    assert!(stopped.contains(&"api".to_owned()) && stopped.contains(&"job".to_owned()));
    for name in ["postgres", "api", "job"] {
        assert_eq!(
            fixture.status(name).await,
            ResourceStatus::Stopped,
            "{name}"
        );
    }
}

#[tokio::test]
async fn start_manual_parent_starts_stopped_dependents_in_topological_order() {
    let fixture = fixture(PARENT_AND_CHILDREN);

    fixture
        .run("parent", WITH_DEPENDENTS)
        .await
        .expect("start succeeds");

    let started = fixture.started();
    assert_eq!(started.len(), 3, "got {started:?}");
    assert_eq!(started[0], "parent");
    for name in ["parent", "child_one", "child_two"] {
        assert_eq!(
            fixture.status(name).await,
            ResourceStatus::Running,
            "{name}"
        );
    }
}

#[tokio::test]
async fn start_automatic_restarts_automatic_dependents_only() {
    let fixture = Fixture::booted(DATABASE_STACK).await;
    fixture
        .run("postgres", Operation::Stop)
        .await
        .expect("stop succeeds");
    let before = fixture.started().len();

    fixture
        .run("postgres", WITH_DEPENDENTS)
        .await
        .expect("start succeeds");

    let started = fixture.started();
    assert_eq!(&started[before..], ["postgres", "api"], "got {started:?}");
    assert_eq!(fixture.status("api").await, ResourceStatus::Running);
    assert_eq!(fixture.status("job").await, ResourceStatus::Stopped);
}

#[tokio::test]
async fn start_resource_only_starts_dependencies_but_nothing_below() {
    let fixture = fixture(PARENT_AND_CHILDREN);

    fixture
        .run("parent", RESOURCE_ONLY)
        .await
        .expect("start succeeds");

    assert_eq!(fixture.started(), vec!["parent"]);
    assert_eq!(fixture.status("child_one").await, ResourceStatus::Stopped);
    assert_eq!(fixture.status("child_two").await, ResourceStatus::Stopped);
}

#[tokio::test]
async fn start_resource_only_in_the_middle_of_a_chain_starts_its_dependency_not_its_dependent() {
    let fixture = fixture(MANUAL_CHAIN);

    fixture
        .run("second", RESOURCE_ONLY)
        .await
        .expect("start succeeds");

    assert_eq!(fixture.started(), vec!["first", "second"]);
    assert_eq!(fixture.status("first").await, ResourceStatus::Running);
    assert_eq!(fixture.status("second").await, ResourceStatus::Running);
    assert_eq!(fixture.status("third").await, ResourceStatus::Stopped);
}

#[tokio::test]
async fn start_child_starts_parent_alone_first() {
    let fixture = fixture(PARENT_AND_CHILDREN);

    fixture
        .run("child_one", WITH_DEPENDENTS)
        .await
        .expect("start succeeds");

    assert_eq!(fixture.started(), vec!["parent", "child_one"]);
    assert_eq!(fixture.status("child_two").await, ResourceStatus::Stopped);
}

#[tokio::test]
async fn stop_clears_outputs_and_restarted_dependent_reads_new_ones() {
    let fixture = Fixture::booted(DATABASE_STACK).await;
    fixture
        .run("postgres", Operation::Stop)
        .await
        .expect("stop succeeds");

    fixture
        .run("postgres", WITH_DEPENDENTS)
        .await
        .expect("start succeeds");

    let api_specs: Vec<_> = fixture
        .runtime
        .started_specs()
        .into_iter()
        .filter(|spec| spec.name == "app_api")
        .collect();
    assert_eq!(
        api_specs.len(),
        2,
        "api must start again after the database"
    );
    let urls: Vec<&String> = api_specs
        .iter()
        .map(|spec| {
            spec.env
                .get("DATABASE_URL")
                .expect("api reads the database url")
        })
        .collect();
    assert!(
        urls.iter().all(|url| url.starts_with("postgres://")),
        "got {urls:?}"
    );
    let database_password = fixture
        .runtime
        .started_specs()
        .into_iter()
        .rev()
        .find(|spec| spec.name == "app_postgres")
        .and_then(|spec| spec.env.get("POSTGRES_PASSWORD").cloned())
        .expect("the database starts with a password");
    assert!(
        urls[1].contains(&database_password),
        "the restarted api must read the password of the restarted database"
    );
    assert_eq!(fixture.status("api").await, ResourceStatus::Running);
}

#[tokio::test]
async fn start_failure_midway_keeps_started_nodes_and_leaves_rest_stopped() {
    let fixture = fixture(MANUAL_CHAIN);
    fixture.runtime.fail_on("app_second");

    let err = fixture
        .run("first", WITH_DEPENDENTS)
        .await
        .expect_err("the second node fails to start");

    assert!(matches!(err, LifecycleError::Start { .. }), "got: {err:?}");
    assert_eq!(fixture.status("first").await, ResourceStatus::Running);
    assert_eq!(fixture.status("second").await, ResourceStatus::Failed);
    assert_eq!(fixture.status("third").await, ResourceStatus::Stopped);
}

#[tokio::test]
async fn stop_failure_on_dependent_leaves_resource_running() {
    let fixture = Fixture::booted(DATABASE_STACK).await;
    fixture.runtime.fail_stop_on("app_api");

    let err = fixture
        .run("postgres", Operation::Stop)
        .await
        .expect_err("the dependent refuses to stop");

    assert!(matches!(err, LifecycleError::Stop { .. }), "got: {err:?}");
    assert_eq!(fixture.status("postgres").await, ResourceStatus::Running);
    assert_eq!(fixture.status("api").await, ResourceStatus::Failed);
}

#[tokio::test]
async fn stop_failed_resource_without_container_becomes_stopped() {
    let fixture = Fixture::booted(DATABASE_STACK).await;
    fixture.runtime.fail_on("app_job");
    fixture
        .run("job", RESOURCE_ONLY)
        .await
        .expect_err("the job fails to start");
    assert_eq!(fixture.status("job").await, ResourceStatus::Failed);
    let stopped_before = fixture.stopped().len();

    fixture
        .run("job", Operation::Stop)
        .await
        .expect("stopping a failed resource succeeds");

    assert_eq!(fixture.status("job").await, ResourceStatus::Stopped);
    assert_eq!(
        fixture.stopped().len(),
        stopped_before,
        "there was no container to stop"
    );
}

#[tokio::test]
async fn restart_with_stopped_dependency_fails_fast() {
    let fixture = fixture(PARENT_AND_CHILDREN);
    fixture
        .run("child_one", WITH_DEPENDENTS)
        .await
        .expect("start succeeds");
    fixture.runtime.exit_with("app_parent", Some(0));
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.status("parent").await != ResourceStatus::Stopped {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the parent is seen finished");

    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        fixture.run("child_one", Operation::Restart),
    )
    .await
    .expect("restart returns without waiting");

    assert!(
        matches!(outcome, Err(LifecycleError::DependencyStopped { .. })),
        "got: {outcome:?}"
    );
    assert_eq!(
        fixture.status("child_one").await,
        ResourceStatus::Running,
        "a refused restart leaves the running resource untouched"
    );
}

#[tokio::test]
async fn permit_runs_only_the_work_admitted_when_a_dependency_ends_before_it_runs() {
    let fixture = fixture(PARENT_AND_CHILDREN);
    fixture
        .run("parent", RESOURCE_ONLY)
        .await
        .expect("the parent starts");
    let permit = fixture
        .manager
        .try_begin("child_one", RESOURCE_ONLY)
        .expect("admitted while the parent is running");
    fixture.runtime.exit_with("app_parent", Some(0));
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.status("parent").await != ResourceStatus::Stopped {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the parent is seen finished");

    let _ = tokio::time::timeout(Duration::from_secs(1), fixture.manager.run_locked(&permit)).await;
    drop(permit);

    let parent_starts = fixture
        .started()
        .iter()
        .filter(|name| name.as_str() == "parent")
        .count();
    assert_eq!(
        parent_starts,
        1,
        "the parent was not part of the admitted work and must not be started again: {:?}",
        fixture.started()
    );
}
