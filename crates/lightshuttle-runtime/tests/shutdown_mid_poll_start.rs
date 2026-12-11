//! A shutdown request that arrives while a start is in the middle of a
//! synchronous stretch (a process spawn) must still stop what that start
//! creates: the cancelled startup is waited for before the teardown reads
//! the state.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, ResourceStatus,
    ShutdownListener, ShutdownSignal,
};

const GRACE: Duration = Duration::from_secs(5);
const BLOCK: Duration = Duration::from_millis(600);
const SIGNAL_AFTER: Duration = Duration::from_millis(200);

const SINGLE: &str = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
";

const PAIR: &str = r"
project:
  name: app
resources:
  web:
    container:
      image: alpine
  api:
    container:
      image: alpine
";

fn manager_with(yaml: &str, runtime: &MockRuntime) -> Arc<LifecycleManager<MockRuntime>> {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime.clone());
    Arc::new(manager)
}

fn listener_signalled_after(delay: Duration, signal: ShutdownSignal) -> ShutdownListener {
    let (sender, listener) = ShutdownListener::channel();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = sender.send(signal).await;
    });
    listener
}

async fn statuses(manager: &Arc<LifecycleManager<MockRuntime>>) -> Vec<ResourceStatus> {
    ManagerHandle::new(Arc::clone(manager))
        .list()
        .await
        .expect("list succeeds")
        .into_iter()
        .map(|view| view.status)
        .collect()
}

fn assert_stopped_and_removed(runtime: &MockRuntime, name: &str) {
    assert!(
        runtime.started_resources().contains(&name.to_owned()),
        "`{name}` must have been created by the cancelled start"
    );
    assert!(
        runtime.stopped_resources().contains(&name.to_owned()),
        "`{name}` was created during the signal and never stopped, stopped: {:?}",
        runtime.stopped_resources()
    );
    assert!(
        runtime.removed_resources().contains(&name.to_owned()),
        "`{name}` was created during the signal and never removed, removed: {:?}",
        runtime.removed_resources()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signal_while_a_start_holds_its_thread_stops_the_resource_it_creates() {
    let runtime = MockRuntime::new();
    runtime.block_thread_during_start_of("app_web", BLOCK);
    let manager = manager_with(SINGLE, &runtime);
    let listener = listener_signalled_after(SIGNAL_AFTER, ShutdownSignal::Terminate);
    let began = Instant::now();

    let outcome = tokio::time::timeout(
        BLOCK + Duration::from_secs(1),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(
        matches!(outcome, Ok(Ok(()))),
        "a request during the startup is a clean stop, got {outcome:?}"
    );
    assert!(
        began.elapsed() < BLOCK + Duration::from_secs(1),
        "returned after {:?}, the grace must not be waited",
        began.elapsed()
    );
    assert_stopped_and_removed(&runtime, "app_web");
    let statuses = statuses(&manager).await;
    assert!(
        statuses
            .iter()
            .all(|status| matches!(status, ResourceStatus::Stopped | ResourceStatus::Failed)),
        "every resource must end terminal, got {statuses:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signal_while_two_starts_hold_their_threads_leaves_nothing() {
    let runtime = MockRuntime::new();
    runtime.block_thread_during_start_of("app_web", BLOCK);
    runtime.block_thread_during_start_of("app_api", BLOCK);
    let manager = manager_with(PAIR, &runtime);
    let listener = listener_signalled_after(SIGNAL_AFTER, ShutdownSignal::Interrupt);

    let outcome = tokio::time::timeout(
        BLOCK + Duration::from_secs(1),
        manager.run_until_signal_with(listener, GRACE),
    )
    .await;

    assert!(matches!(outcome, Ok(Ok(()))), "got {outcome:?}");
    assert_stopped_and_removed(&runtime, "app_web");
    assert_stopped_and_removed(&runtime, "app_api");
}
