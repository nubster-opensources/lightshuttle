//! A project made only of `process` resources must start, run and stop when
//! the container daemon does not answer, through the same path `up` takes.
//!
//! The daemon is made unreachable by
//! [`lightshuttle_runtime::testkit::host_runtime_with_unreachable_daemon`], a
//! client whose every request is refused, which behaves the same on Windows,
//! Linux and macOS.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::testkit::host_runtime_with_unreachable_daemon;
use lightshuttle_runtime::{InstanceScope, LifecycleManager, LifecyclePlan, ResourceRuntime};

#[cfg(unix)]
const LONG_RUNNING_COMMAND: &str = r#"["sh", "-c", "sleep 30"]"#;

#[cfg(windows)]
const LONG_RUNNING_COMMAND: &str = r#"["cmd", "/C", "ping -n 31 127.0.0.1 >nul"]"#;

/// The lifecycle manager is what `up` drives: it removes any stale container
/// by name before the first start, which is where the missing daemon used to
/// abort a project that holds no container at all.
#[tokio::test]
async fn the_manager_starts_and_stops_a_process_only_project_without_a_daemon() {
    let manifest = Manifest::parse(&format!(
        "project:\n  name: nodaemon\nresources:\n  worker:\n    process:\n      command: {LONG_RUNNING_COMMAND}\n"
    ))
    .expect("a process-only manifest parses");
    let plan = LifecyclePlan::from_manifest(&manifest).expect("plan builds");
    let tmp = tempfile::tempdir().expect("temp state root is created");
    let runtime = host_runtime_with_unreachable_daemon(tmp.path()).expect("runtime is built");

    let (manager, _events) = LifecycleManager::new(plan, runtime);
    let started = manager.start_all().await;
    let stopped = manager.stop_all(Duration::from_millis(200)).await;

    started.expect("a process-only project starts with no daemon");
    stopped.expect("a process-only project stops with no daemon");
}

/// The address a process binds to falls back to the loopback when the daemon
/// does not answer, instead of failing the start.
#[tokio::test]
async fn the_bind_address_is_the_loopback_when_the_daemon_is_unreachable() {
    let tmp = tempfile::tempdir().expect("temp state root is created");
    let runtime = host_runtime_with_unreachable_daemon(tmp.path()).expect("runtime is built");

    let address = runtime
        .process_bind_address(&InstanceScope::primary("nodaemon"))
        .await
        .expect("an unreachable daemon is not an error for the bind address");

    assert_eq!(address, IpAddr::V4(Ipv4Addr::LOCALHOST));
}
