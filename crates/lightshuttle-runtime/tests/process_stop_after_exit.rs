//! The check that stopping a process which already exited on its own returns.
//!
//! A supervised process that ends by itself is observed by polling `inspect`.
//! On Windows each poll consumes a packet from the job object's completion
//! queue, so by the time `stop` runs the queue is empty and nothing will ever
//! feed it again: a `stop` that waits on the child then waits forever. `stop`
//! and `down` on a process that already ended must return anyway.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use lightshuttle_runtime::{ContainerStatus, ProcessRuntime, ResourceId};
use lightshuttle_spec::ProcessSpec;

const GRACE: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const DRAINING_POLLS: usize = 10;

#[cfg(windows)]
fn exiting_command() -> Vec<String> {
    vec!["cmd".to_owned(), "/C".to_owned(), "exit 0".to_owned()]
}

#[cfg(unix)]
fn exiting_command() -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()]
}

#[tokio::test]
async fn stopping_a_process_that_already_exited_returns() {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = ProcessRuntime::new(root.path());
    let spec = ProcessSpec::new(
        "stop-after-exit_probe".to_owned(),
        InstanceScope::primary("stop-after-exit"),
        "probe".to_owned(),
        exiting_command(),
    );
    let id: ResourceId = runtime
        .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await
        .expect("process starts");

    let deadline = tokio::time::Instant::now() + DEADLINE;
    let has_ended = loop {
        let status = runtime
            .inspect(&id)
            .await
            .expect("a started process can be inspected");
        if matches!(status, ContainerStatus::Stopped { .. }) {
            break true;
        }
        if tokio::time::Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    assert!(has_ended, "the short command must end on its own");

    // Observers keep polling after the end: each poll drains one more packet
    // from the job's completion queue, which is the state `stop` must survive.
    for _ in 0..DRAINING_POLLS {
        runtime
            .inspect(&id)
            .await
            .expect("an ended process can still be inspected");
        tokio::time::sleep(POLL_INTERVAL).await;
    }

    let outcome = tokio::time::timeout(DEADLINE, runtime.stop(&id, GRACE)).await;

    let result = outcome.expect(
        "stopping a process that already exited must return before the deadline, \
         not wait on a job whose completion queue the polling already drained",
    );
    result.expect("stopping a process that already exited succeeds");
}
