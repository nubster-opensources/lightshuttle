//! The port of a native process in a fork.
//!
//! The declared port of a process belongs to the primary instance, so a fork
//! reserves a free loopback port before the start, tells the process through
//! `PORT`, and hands that port to its dependants. The primary reserves
//! nothing and injects nothing.
//!
//! These tests spawn real processes and need no container daemon.

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use lightshuttle_runtime::{InstanceKey, InstanceScope, ProcessRuntime, ResourceId, RuntimeError};
use lightshuttle_spec::ProcessSpec;

const DECLARED_PORT: u16 = 3000;
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn fork() -> InstanceScope {
    let key = InstanceKey::parse("k").expect("valid key");
    InstanceScope::keyed("reserve", key, PathBuf::from("/w"))
}

/// Prints the value `PORT` holds between brackets, then stays alive.
#[cfg(unix)]
fn print_port_command() -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        "echo \"[$PORT]\"; sleep 30".to_owned(),
    ]
}

#[cfg(windows)]
fn print_port_command() -> Vec<String> {
    vec![
        "cmd".to_owned(),
        "/C".to_owned(),
        "echo [%PORT%] && ping -n 30 127.0.0.1 >nul".to_owned(),
    ]
}

fn spec(scope: InstanceScope, port: Option<u16>) -> ProcessSpec {
    let mut spec = ProcessSpec::new(
        format!("{}_web", scope.effective_name()),
        scope,
        "web".to_owned(),
        print_port_command(),
    );
    spec.port = port;
    spec
}

async fn printed_port(runtime: &ProcessRuntime, id: &ResourceId) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let mut stream = runtime.logs(id, false).await.expect("logs are readable");
        let mut text = String::new();
        while let Some(chunk) = stream.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.expect("chunk reads").bytes));
        }
        if let Some((start, length)) = text
            .find('[')
            .and_then(|start| text[start..].find(']').map(|length| (start, length)))
        {
            return text[start + 1..start + length].to_owned();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the process printed nothing: {text:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stop(runtime: &ProcessRuntime, id: &ResourceId) {
    let _ = runtime.stop(id, Duration::from_millis(200)).await;
}

#[tokio::test]
async fn a_fork_process_receives_port_and_publishes_it() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());

    let id = runtime
        .start(&spec(fork(), Some(DECLARED_PORT)), LOOPBACK)
        .await
        .expect("the fork process starts");
    let published = runtime.published_ports(&id).expect("ports are known");
    let printed = printed_port(&runtime, &id).await;
    stop(&runtime, &id).await;

    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0].container_port, DECLARED_PORT);
    assert_ne!(published[0].host_port, 0);
    assert_ne!(published[0].host_port, DECLARED_PORT);
    assert_eq!(
        printed,
        published[0].host_port.to_string(),
        "PORT is the port published to the dependants"
    );
}

#[tokio::test]
async fn a_declared_port_variable_is_never_overwritten() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());
    let mut declared = spec(fork(), Some(DECLARED_PORT));
    declared.env.insert("PORT".to_owned(), "7777".to_owned());

    let id = runtime
        .start(&declared, LOOPBACK)
        .await
        .expect("the fork process starts");
    let printed = printed_port(&runtime, &id).await;
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    assert_eq!(printed, "7777");
    assert_ne!(published[0].host_port, DECLARED_PORT);
}

#[tokio::test]
async fn the_primary_injects_nothing() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());

    let id = runtime
        .start(
            &spec(InstanceScope::primary("reserve"), Some(DECLARED_PORT)),
            LOOPBACK,
        )
        .await
        .expect("the primary process starts");
    let printed = printed_port(&runtime, &id).await;
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    // An unset variable prints as nothing on Unix and as itself under `cmd`.
    assert!(
        printed.is_empty() || printed == "%PORT%",
        "the primary must not receive PORT, got `{printed}`"
    );
    assert_eq!(published[0].host_port, DECLARED_PORT);
    assert_eq!(published[0].container_port, DECLARED_PORT);
}

#[tokio::test]
async fn a_fork_process_without_a_port_gets_nothing() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());

    let id = runtime
        .start(&spec(fork(), None), LOOPBACK)
        .await
        .expect("the process starts");
    let printed = printed_port(&runtime, &id).await;
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    assert!(printed.is_empty() || printed == "%PORT%", "got `{printed}`");
    assert!(published.is_empty());
}

#[tokio::test]
async fn a_process_that_ignores_port_fails_with_a_hint() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());
    let id = runtime
        .start(&spec(fork(), Some(DECLARED_PORT)), LOOPBACK)
        .await
        .expect("the fork process starts");
    let reserved = runtime.published_ports(&id).expect("ports are known")[0].host_port;

    // The process sleeps: it listens on its hard-coded port at best, never on
    // the reserved one.
    let outcome = runtime
        .wait_listening(&id, Duration::from_millis(300))
        .await;
    stop(&runtime, &id).await;

    let error = outcome.expect_err("nothing listens on the reserved port");
    assert!(matches!(error, RuntimeError::ProcessNotListening { .. }));
    let message = error.to_string();
    assert!(
        message.contains(&format!("PORT={reserved}")),
        "the message names PORT and the expected port: {message}"
    );
}

#[tokio::test]
async fn a_process_listening_on_its_reserved_port_is_healthy() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());
    let id = runtime
        .start(&spec(fork(), Some(DECLARED_PORT)), LOOPBACK)
        .await
        .expect("the fork process starts");
    let reserved = runtime.published_ports(&id).expect("ports are known")[0].host_port;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, reserved)).expect("port is free");

    let outcome = runtime.wait_listening(&id, Duration::from_secs(5)).await;
    drop(listener);
    stop(&runtime, &id).await;

    outcome.expect("a listener on the reserved port is healthy");
}

#[tokio::test]
async fn the_primary_is_never_probed() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = ProcessRuntime::new(root.path());
    let id = runtime
        .start(
            &spec(InstanceScope::primary("reserve"), Some(DECLARED_PORT)),
            LOOPBACK,
        )
        .await
        .expect("the primary process starts");

    let outcome = runtime
        .wait_listening(&id, Duration::from_millis(100))
        .await;
    stop(&runtime, &id).await;

    outcome.expect("the primary keeps the behaviour of v0.6.1: no probe");
}
