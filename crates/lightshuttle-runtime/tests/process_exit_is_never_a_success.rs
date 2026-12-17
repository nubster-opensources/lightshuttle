//! A `process` resource is a long-running service, so every way it can end is
//! a failure, an exit with status zero included.
//!
//! A dependent does not wait for its antecedent to finish, it waits for it to
//! stand up. A process that returned zero has stopped serving, and reporting
//! that as success would let its dependents start against nothing and fail
//! later, somewhere else, for a reason that no longer points here.
//!
//! # Why this file exists beside `lightshuttle/tests/process_lifecycle.rs`
//!
//! That file covers the same rule, and more thoroughly, but it carries
//! `#![cfg(unix)]`: on Windows the whole file disappears, the test binary
//! starts empty, and nothing says so. The rule would then be enforced by the
//! code and checked by nobody on the platform this is most often developed on.
//!
//! These tests run everywhere, by spawning the shortest possible program that
//! the platform can run, and by asking the runtime what it made of its exit.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use lightshuttle_runtime::{ContainerStatus, HostRuntime, ProcessRuntime, ResourceRuntime};
use lightshuttle_spec::{ProcessSpec, ResourceSpec};

mod common;

/// How long a one-shot probe is given to be reaped. Generous on purpose: a
/// loaded runner may take seconds to schedule a child, and a passing run does
/// not wait for it, because the poll returns as soon as the probe is seen
/// stopped.
const REAP_DEADLINE: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A command that ends immediately with `code`, on either platform.
#[cfg(unix)]
fn exit_with(code: i32) -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), format!("exit {code}")]
}

#[cfg(windows)]
fn exit_with(code: i32) -> Vec<String> {
    vec!["cmd".to_owned(), "/C".to_owned(), format!("exit {code}")]
}

/// Starts a process that ends with `code` and reports how the runtime saw it.
async fn status_after_exiting_with(code: i32) -> ContainerStatus {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = ProcessRuntime::new(root.path());
    let spec = ProcessSpec::new(
        "exits_probe".to_owned(),
        InstanceScope::primary("exits"),
        "probe".to_owned(),
        exit_with(code),
    );

    let id = runtime
        .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await
        .expect("the probe starts");

    // The probe is a one-shot: give the operating system time to reap it
    // before asking what became of it.
    common::poll_until(REAP_DEADLINE, POLL_INTERVAL, || async {
        matches!(
            runtime.inspect(&id).await,
            Ok(ContainerStatus::Stopped { .. })
        )
    })
    .await;

    runtime
        .inspect(&id)
        .await
        .expect("the probe is inspectable")
}

/// The case the arbitration turns on. Nothing else in this suite would notice
/// a runtime that quietly treated zero as "still fine".
#[tokio::test]
async fn an_exit_with_status_zero_is_reported_as_stopped_not_running() {
    let status = status_after_exiting_with(0).await;

    assert_eq!(
        status,
        ContainerStatus::Stopped { exit_code: Some(0) },
        "a process that returned zero has stopped serving; for a long-running \
         service that is a failure, not a success"
    );
}

/// The contrast, so the assertion above cannot be satisfied by a runtime that
/// calls everything stopped regardless of what happened.
#[tokio::test]
async fn a_non_zero_exit_is_reported_with_its_exact_code() {
    let status = status_after_exiting_with(3).await;

    assert_eq!(status, ContainerStatus::Stopped { exit_code: Some(3) });
}

/// The rule itself, not only the status it rests on: a process that ended
/// with status zero must make `wait_healthy` fail, so a dependent never starts
/// against a service that already returned.
///
/// This drives the path the lifecycle manager takes, `HostRuntime::wait_healthy`
/// on a supervised process. It needs no container daemon: the runtime connects
/// lazily and a process never reaches for it. While the probe is still alive
/// `wait_healthy` succeeds, so the call is repeated until the exit is observed
/// or the deadline elapses.
#[tokio::test]
async fn a_process_that_exits_with_status_zero_is_never_reported_healthy() {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = HostRuntime::connect(root.path()).expect("the host runtime is built");
    let spec = ProcessSpec::new(
        "exits_zero_probe".to_owned(),
        InstanceScope::primary("exits"),
        "probe".to_owned(),
        exit_with(0),
    );
    let id = runtime
        .start(&ResourceSpec::Process(spec))
        .await
        .expect("the probe starts");

    common::poll_until(REAP_DEADLINE, POLL_INTERVAL, || async {
        runtime
            .wait_healthy(&id, Duration::from_secs(1))
            .await
            .is_err()
    })
    .await;

    let error = runtime
        .wait_healthy(&id, Duration::from_secs(1))
        .await
        .expect_err("a process that returned status zero must be reported as a failure");
    assert!(
        matches!(
            &error,
            lightshuttle_runtime::RuntimeError::ProcessExited {
                resource,
                exit_code: Some(0),
            } if resource == "probe"
        ),
        "the failure must name the process and the zero status it saw; got: {error:?}"
    );
}
