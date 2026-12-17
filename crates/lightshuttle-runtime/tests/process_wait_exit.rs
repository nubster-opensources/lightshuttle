//! `ResourceRuntime::wait_exit`: how the runtimes report that a resource
//! ended on its own, and how the manager reads that end for a manual process.
//!
//! These tests run on every platform, by spawning the shortest program the
//! platform can run.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::{MockRuntime, host_runtime_with_unreachable_daemon};
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleManager, LifecyclePlan, ManagerHandle, Operation, ProcessRuntime,
    ResourceRuntime, ResourceStatus, StartScope,
};
use lightshuttle_spec::{ContainerSpec, ImageSource, ProcessSpec, ResourceSpec};

#[cfg(unix)]
fn exit_command(code: i32) -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), format!("exit {code}")]
}

#[cfg(windows)]
fn exit_command(code: i32) -> Vec<String> {
    vec!["cmd".to_owned(), "/C".to_owned(), format!("exit {code}")]
}

async fn wait_exit_of_a_process_ending_with(code: i32) -> Option<i32> {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = ProcessRuntime::new(root.path());
    let spec = ProcessSpec::new(
        "wait_probe".to_owned(),
        InstanceScope::primary("wait"),
        "probe".to_owned(),
        exit_command(code),
    );
    let id = runtime
        .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await
        .expect("the probe starts");

    tokio::time::timeout(Duration::from_secs(10), runtime.wait_exit(&id))
        .await
        .expect("a process that ends is reported")
        .expect("the probe is known to the runtime")
}

#[tokio::test]
async fn process_wait_exit_reports_zero() {
    assert_eq!(wait_exit_of_a_process_ending_with(0).await, Some(0));
}

#[tokio::test]
async fn process_wait_exit_reports_non_zero() {
    assert_eq!(wait_exit_of_a_process_ending_with(3).await, Some(3));
}

fn container(name: &str) -> ResourceSpec {
    ResourceSpec::Container(ContainerSpec::new(
        name.to_owned(),
        InstanceScope::primary("wait"),
        name.to_owned(),
        ImageSource::Pull("alpine:3.20".to_owned()),
    ))
}

#[tokio::test]
async fn mock_wait_exit_returns_configured_code() {
    let runtime = MockRuntime::new();
    let id = runtime.start(&container("probe")).await.expect("starts");

    runtime.exit_with("probe", Some(7));

    let code = tokio::time::timeout(Duration::from_secs(1), runtime.wait_exit(&id))
        .await
        .expect("the configured end is reported")
        .expect("the resource is known");
    assert_eq!(code, Some(7));
}

#[tokio::test]
async fn mock_wait_exit_pends_until_exit() {
    let runtime = MockRuntime::new();
    let id = runtime.start(&container("probe")).await.expect("starts");

    let still_running =
        tokio::time::timeout(Duration::from_millis(100), runtime.wait_exit(&id)).await;

    assert!(
        still_running.is_err(),
        "a resource that keeps running must not resolve, got {still_running:?}"
    );
}

#[cfg(unix)]
const MANUAL_PROCESS: &str = r"
project:
  name: wait
resources:
  job:
    process:
      command: [sh, -c, 'exit 0']
      start: manual
";

#[cfg(windows)]
const MANUAL_PROCESS: &str = r"
project:
  name: wait
resources:
  job:
    process:
      command: [cmd, /C, 'exit 0']
      start: manual
";

/// The process may end inside the health wait (straight to `Stopped`) or just
/// after it (`Running`, then `Stopped` by the exit watcher), depending on the
/// speed of the machine: the test waits for the settled status either way.
#[tokio::test]
async fn manual_process_exiting_zero_ends_stopped_not_failed() {
    let manifest = Manifest::parse(MANUAL_PROCESS).expect("manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = host_runtime_with_unreachable_daemon(root.path()).expect("runtime builds");
    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let manager = Arc::new(manager);
    let handle = ManagerHandle::new(Arc::clone(&manager));

    let permit = manager
        .try_begin("job", Operation::Start(StartScope::ResourceOnly))
        .expect("the manual job is admitted");
    let _ = manager.run_locked(&permit).await;
    drop(permit);

    let view = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let view = handle.get("job").await.expect("the job exists");
            if matches!(
                view.status,
                ResourceStatus::Stopped | ResourceStatus::Failed
            ) {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the job settles");
    assert_eq!(view.status, ResourceStatus::Stopped);
    assert_eq!(view.exit_code, Some(0));
    assert!(view.last_error.is_none(), "got {:?}", view.last_error);
}
