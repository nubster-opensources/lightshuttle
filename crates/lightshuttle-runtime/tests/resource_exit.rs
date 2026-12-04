//! A resource that ends on its own: how the manager reads the end, and what
//! it leaves alone. Driven through the in-memory `MockRuntime` testkit, whose
//! `exit_with` ends a started resource and `exit_on_stop` makes a requested
//! stop end it too.

use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleError, LifecycleEvent, LifecycleHandle, LifecycleManager, LifecyclePlan,
    ManagerHandle, Operation, ResourceStatus, ResourceView, StartScope,
};
use tokio::sync::broadcast;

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
";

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
    async fn run(&self, resource: &str, operation: Operation) -> Result<(), LifecycleError> {
        let permit = self.manager.try_begin(resource, operation)?;
        let outcome = self.manager.run_locked(&permit).await;
        drop(permit);
        outcome
    }

    async fn view(&self, resource: &str) -> ResourceView {
        self.handle.get(resource).await.expect("resource exists")
    }

    async fn wait_for(&self, resource: &str, status: ResourceStatus) -> ResourceView {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let view = self.view(resource).await;
                if view.status == status {
                    return view;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("`{resource}` never became {status:?}"))
    }
}

const WITH_DEPENDENTS: Operation = Operation::Start(StartScope::WithDependents);

#[tokio::test]
async fn manual_exit_zero_becomes_stopped_with_exit_code() {
    let fixture = fixture(PARENT_AND_CHILDREN);
    fixture
        .run("parent", Operation::Start(StartScope::ResourceOnly))
        .await
        .expect("start succeeds");

    fixture.runtime.exit_with("app_parent", Some(0));

    let view = fixture.wait_for("parent", ResourceStatus::Stopped).await;
    assert_eq!(view.exit_code, Some(0));
}

#[tokio::test]
async fn manual_exit_zero_during_health_wait_is_stopped_not_failed() {
    let fixture = Arc::new(fixture(PARENT_AND_CHILDREN));
    let starting = Arc::clone(&fixture);
    let start = tokio::spawn(async move {
        starting
            .run("parent", Operation::Start(StartScope::ResourceOnly))
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.runtime.started_resources().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the parent is started");

    fixture.runtime.exit_with("app_parent", Some(0));
    let _ = start.await.expect("start task joins");

    let view = fixture.wait_for("parent", ResourceStatus::Stopped).await;
    assert_eq!(view.exit_code, Some(0));
    assert!(view.last_error.is_none(), "got {:?}", view.last_error);
}

#[tokio::test]
async fn manual_exit_non_zero_becomes_failed_with_code() {
    let fixture = fixture(PARENT_AND_CHILDREN);
    fixture
        .run("parent", Operation::Start(StartScope::ResourceOnly))
        .await
        .expect("start succeeds");

    fixture.runtime.exit_with("app_parent", Some(3));

    let view = fixture.wait_for("parent", ResourceStatus::Failed).await;
    assert_eq!(view.exit_code, Some(3));
    let reason = view.last_error.expect("the failure carries its reason");
    assert!(
        reason.contains('3'),
        "the reason names the code, got {reason}"
    );
}

#[tokio::test]
async fn automatic_exit_after_start_becomes_failed() {
    let fixture = fixture(DATABASE_STACK);
    fixture
        .manager
        .start_all()
        .await
        .expect("start_all succeeds");

    fixture.runtime.exit_with("app_api", Some(0));

    fixture.wait_for("api", ResourceStatus::Failed).await;
}

#[tokio::test]
async fn requested_stop_is_never_read_as_an_exit() {
    let mut fixture = fixture(DATABASE_STACK);
    fixture
        .manager
        .start_all()
        .await
        .expect("start_all succeeds");
    fixture.runtime.exit_on_stop(true);
    let _ = std::iter::from_fn(|| fixture.events.try_recv().ok()).count();

    fixture
        .run("postgres", Operation::Stop)
        .await
        .expect("stop succeeds");
    tokio::time::sleep(Duration::from_millis(100)).await;

    for name in ["postgres", "api"] {
        let view = fixture.view(name).await;
        assert_eq!(view.status, ResourceStatus::Stopped, "{name}");
        assert_eq!(view.exit_code, None, "{name}: a requested stop is no exit");
    }
    let failures = std::iter::from_fn(|| fixture.events.try_recv().ok())
        .filter(|event| matches!(event, LifecycleEvent::ResourceFailed { .. }))
        .count();
    assert_eq!(failures, 0, "a requested stop must not fail anything");
}

#[tokio::test]
async fn exit_does_not_cascade_to_running_dependents() {
    let fixture = fixture(PARENT_AND_CHILDREN);
    fixture
        .run("child_one", WITH_DEPENDENTS)
        .await
        .expect("start succeeds");

    fixture.runtime.exit_with("app_parent", Some(0));

    fixture.wait_for("parent", ResourceStatus::Stopped).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fixture.view("child_one").await.status,
        ResourceStatus::Running
    );
}

#[tokio::test]
async fn pending_dependent_of_finished_manual_fails_with_dependency_stopped() {
    let fixture = Arc::new(fixture(PARENT_AND_CHILDREN));
    let starting = Arc::clone(&fixture);
    let start = tokio::spawn(async move { starting.run("parent", WITH_DEPENDENTS).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.runtime.started_resources().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the parent is started");

    fixture.runtime.exit_with("app_parent", Some(0));
    let outcome = start.await.expect("start task joins");

    assert!(
        matches!(
            &outcome,
            Err(LifecycleError::DependencyStopped { dependency, .. }) if dependency == "parent"
        ),
        "got: {outcome:?}"
    );
    for name in ["child_one", "child_two"] {
        assert_ne!(
            fixture.view(name).await.status,
            ResourceStatus::Running,
            "{name}"
        );
    }
}

#[tokio::test]
async fn start_after_exit_removes_the_residual_container() {
    let fixture = fixture(PARENT_AND_CHILDREN);
    fixture
        .run("parent", Operation::Start(StartScope::ResourceOnly))
        .await
        .expect("first start succeeds");
    fixture.runtime.exit_with("app_parent", Some(0));
    fixture.wait_for("parent", ResourceStatus::Stopped).await;

    fixture
        .run("parent", Operation::Start(StartScope::ResourceOnly))
        .await
        .expect("second start succeeds");

    assert_eq!(fixture.view("parent").await.status, ResourceStatus::Running);
    assert_eq!(fixture.runtime.started_resources().len(), 2);
    assert_eq!(
        fixture.runtime.call_journal(),
        vec![
            "start app_parent".to_owned(),
            "remove app_parent".to_owned(),
            "start app_parent".to_owned(),
        ],
        "the exited container must be removed between the two starts"
    );
}
