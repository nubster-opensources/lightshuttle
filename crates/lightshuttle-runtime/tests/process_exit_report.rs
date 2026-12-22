//! A process that ended while the stack was waiting for it to stand up is
//! reported by its manifest name and its status, not as a failure to stop a
//! group "led by 0".

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use lightshuttle_runtime::{HostRuntime, ResourceRuntime, RuntimeError};
use lightshuttle_spec::ProcessSpec;

#[cfg(unix)]
fn exit_with(code: i32) -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), format!("exit {code}")]
}

#[cfg(windows)]
fn exit_with(code: i32) -> Vec<String> {
    vec!["cmd".to_owned(), "/C".to_owned(), format!("exit {code}")]
}

#[tokio::test]
async fn exited_process_is_reported_by_name_and_status() {
    let root = tempfile::tempdir().expect("temp state root is created");
    let runtime = HostRuntime::connect(root.path()).expect("runtime is built");
    let spec = ProcessSpec::new(
        "exitreport_probe".to_owned(),
        InstanceScope::primary("exitreport"),
        "probe".to_owned(),
        exit_with(3),
    );
    let id = runtime
        .processes()
        .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await
        .expect("the probe starts");

    // The probe is a one-shot: give the operating system a moment to reap it.
    let mut outcome = runtime.wait_healthy(&id, Duration::from_secs(1)).await;
    for _ in 0..100 {
        if outcome.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        outcome = runtime.wait_healthy(&id, Duration::from_secs(1)).await;
    }

    let error = outcome.expect_err("a process that already ended is not healthy");
    let message = error.to_string();
    assert!(
        matches!(
            &error,
            RuntimeError::ProcessExited { resource, exit_code: Some(3) } if resource == "probe"
        ),
        "got {error:?}"
    );
    assert!(message.contains("`probe`"), "{message}");
    assert!(message.contains("exited with status 3"), "{message}");
    assert!(!message.contains("led by 0"), "{message}");
}
