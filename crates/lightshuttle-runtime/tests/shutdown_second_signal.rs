//! A second shutdown request during the teardown stops what is left at once,
//! with no grace.

use std::time::{Duration, Instant};

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{LifecycleManager, LifecyclePlan, ShutdownListener, ShutdownSignal};

const GRACE: Duration = Duration::from_secs(20);

/// `worker` depends on `api`, which depends on `db`: the teardown stops
/// `worker` first.
const CHAIN: &str = r"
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
  worker:
    container:
      image: alpine
      depends_on: [api]
";

fn manager_with(runtime: &MockRuntime) -> LifecycleManager<MockRuntime> {
    let manifest = Manifest::parse(CHAIN).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime.clone());
    manager
}

/// Delivers each signal of `schedule` after its own delay from now.
fn listener_fed_by(schedule: Vec<(Duration, ShutdownSignal)>) -> ShutdownListener {
    let (sender, listener) = ShutdownListener::channel();
    tokio::spawn(async move {
        let mut elapsed = Duration::ZERO;
        for (at, signal) in schedule {
            tokio::time::sleep(at.saturating_sub(elapsed)).await;
            elapsed = at;
            let _ = sender.send(signal).await;
        }
    });
    listener
}

async fn run_with(
    runtime: &MockRuntime,
    schedule: Vec<(Duration, ShutdownSignal)>,
    bound: Duration,
) -> Option<Duration> {
    let manager = manager_with(runtime);
    let listener = listener_fed_by(schedule);
    let began = Instant::now();
    let outcome = tokio::time::timeout(bound, manager.run_until_signal_with(listener, GRACE)).await;
    outcome.ok().map(|_| began.elapsed())
}

#[tokio::test]
async fn second_signal_stops_remaining_resources_with_zero_grace() {
    let runtime = MockRuntime::new();
    runtime.hold_stop_of("app_worker", GRACE);

    let finished = run_with(
        &runtime,
        vec![
            (Duration::from_millis(600), ShutdownSignal::Interrupt),
            (Duration::from_millis(900), ShutdownSignal::Interrupt),
        ],
        Duration::from_secs(4),
    )
    .await;

    assert!(finished.is_some(), "the teardown must finish once hurried");
    let graces = runtime.stop_graces();
    assert_eq!(
        graces.first(),
        Some(&("app_worker".to_owned(), GRACE)),
        "the first stop gets the full grace, got {graces:?}"
    );
    for name in ["app_api", "app_db"] {
        let received: Vec<Duration> = graces
            .iter()
            .filter(|(stopped, _)| stopped == name)
            .map(|(_, grace)| *grace)
            .collect();
        assert_eq!(
            received,
            vec![Duration::ZERO],
            "`{name}` must be stopped once, with no grace, got {graces:?}"
        );
    }
}

#[tokio::test]
async fn second_signal_interrupts_the_stop_in_progress() {
    let runtime = MockRuntime::new();
    runtime.hold_stop_of("app_worker", GRACE);

    let finished = run_with(
        &runtime,
        vec![
            (Duration::from_millis(600), ShutdownSignal::Interrupt),
            (Duration::from_millis(900), ShutdownSignal::Interrupt),
        ],
        Duration::from_secs(4),
    )
    .await;

    let elapsed = finished.expect("must finish well under the 20 s grace");
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    let worker_stops: Vec<Duration> = runtime
        .stop_graces()
        .iter()
        .filter(|(name, _)| name == "app_worker")
        .map(|(_, grace)| *grace)
        .collect();
    assert_eq!(
        worker_stops.last(),
        Some(&Duration::ZERO),
        "the stop in progress must be relaunched with no grace, got {worker_stops:?}"
    );
}

#[tokio::test]
async fn without_second_signal_each_stop_gets_full_grace() {
    let runtime = MockRuntime::new();
    for name in ["app_worker", "app_api", "app_db"] {
        runtime.hold_stop_of(name, Duration::from_millis(100));
    }

    let finished = run_with(
        &runtime,
        vec![(Duration::from_millis(600), ShutdownSignal::Interrupt)],
        Duration::from_secs(4),
    )
    .await;

    assert!(finished.is_some(), "a single request tears the stack down");
    let graces = runtime.stop_graces();
    assert_eq!(graces.len(), 3, "got {graces:?}");
    assert!(
        graces.iter().all(|(_, grace)| *grace == GRACE),
        "every stop keeps the full grace, got {graces:?}"
    );
}

#[tokio::test]
async fn terminate_then_interrupt_counts_as_second_signal() {
    let runtime = MockRuntime::new();
    runtime.hold_stop_of("app_worker", GRACE);

    let finished = run_with(
        &runtime,
        vec![
            (Duration::from_millis(600), ShutdownSignal::Terminate),
            (Duration::from_millis(900), ShutdownSignal::Interrupt),
        ],
        Duration::from_secs(4),
    )
    .await;

    assert!(
        finished.is_some(),
        "a SIGTERM then a SIGINT must hurry the teardown"
    );
}

#[tokio::test]
async fn borrowing_run_reports_whether_the_teardown_was_hurried() {
    for (signals, expected) in [(1_usize, false), (2, true)] {
        let runtime = MockRuntime::new();
        runtime.hold_stop_of("app_worker", Duration::from_millis(1200));
        let manager = manager_with(&runtime);
        let schedule = [600_u64, 900]
            .into_iter()
            .take(signals)
            .map(|at| (Duration::from_millis(at), ShutdownSignal::Interrupt))
            .collect();
        let mut listener = listener_fed_by(schedule);

        let (outcome, is_hurried) = tokio::time::timeout(
            Duration::from_secs(6),
            manager.run_until_signal_borrowing(&mut listener, GRACE),
        )
        .await
        .expect("the teardown finishes");

        assert!(outcome.is_ok());
        assert_eq!(is_hurried, expected, "with {signals} signal(s)");
    }
}
