//! A watcher that cannot read the end of a run says so and changes nothing.
//!
//! A daemon that cannot be reached for a moment is not a failure of the
//! resource, so the status stays what it was; the watcher used to give up
//! without a trace, which left no way to tell why a finished resource still
//! read as running.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::MockRuntime;
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, Operation, ResourceStatus,
    StartScope,
};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

const STACK: &str = r"
project:
  name: app
resources:
  job:
    container:
      image: alpine
      start: manual
";

/// Every warning event seen, rendered as `message key=value ...`.
#[derive(Clone, Default)]
struct WarningLog {
    lines: Arc<Mutex<Vec<String>>>,
}

struct LineVisitor(String);

impl Visit for LineVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }
}

impl Subscriber for WarningLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }

    fn new_span(&self, _attributes: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if *event.metadata().level() != Level::WARN {
            return;
        }
        let mut visitor = LineVisitor(String::new());
        event.record(&mut visitor);
        self.lines
            .lock()
            .expect("lines mutex poisoned")
            .push(visitor.0);
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

#[tokio::test]
async fn a_failed_wait_for_the_end_is_logged_and_leaves_the_status_alone() {
    let log = WarningLog::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let manifest = Manifest::parse(STACK).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let runtime = MockRuntime::new();
    runtime.fail_wait_exit_on("app_job");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    let handle = ManagerHandle::new(Arc::clone(&manager));

    let permit = manager
        .try_begin("job", Operation::Start(StartScope::ResourceOnly))
        .expect("start admitted");
    manager.run_locked(&permit).await.expect("start succeeds");
    drop(permit);
    let warned = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let lines = log.lines.lock().expect("lines mutex poisoned").clone();
            if !lines.is_empty() {
                return lines;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the watcher warns instead of giving up silently");

    assert_eq!(warned.len(), 1, "got {warned:?}");
    assert!(warned[0].contains("job"), "names the resource: {warned:?}");
    assert!(
        warned[0].contains("mock wait_exit failure"),
        "carries the error: {warned:?}"
    );
    assert_eq!(
        handle.get("job").await.expect("job exists").status,
        ResourceStatus::Running,
        "an unreachable daemon is not a failure of the resource"
    );
}
