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

/// A runtime that gives a process that never listens 300 ms, not a minute.
fn fast_runtime(root: &std::path::Path) -> ProcessRuntime {
    ProcessRuntime::new(root).with_listen_budget(Duration::from_millis(300))
}

/// What the child sees in `PORT` when nothing sets it for it: whatever the
/// environment of the test run exports, or nothing.
fn ambient_port() -> String {
    std::env::var("PORT").unwrap_or_else(|_| {
        if cfg!(windows) {
            "%PORT%".to_owned()
        } else {
            String::new()
        }
    })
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
    let runtime = fast_runtime(root.path());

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

/// Lowering refuses a fork process that sets `PORT` itself, so none reaches the
/// runtime from a manifest. A spec built by hand that does still gets the
/// reserved port: the declared value never bypasses the reservation.
#[tokio::test]
async fn a_port_variable_that_got_past_lowering_never_bypasses_the_reservation() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let mut declared = spec(fork(), Some(DECLARED_PORT));
    declared.env.insert("PORT".to_owned(), "7777".to_owned());

    let id = runtime
        .start(&declared, LOOPBACK)
        .await
        .expect("the fork process starts");
    let printed = printed_port(&runtime, &id).await;
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    assert_ne!(printed, "7777");
    assert_eq!(printed, published[0].host_port.to_string());
    assert_ne!(published[0].host_port, DECLARED_PORT);
}

#[tokio::test]
async fn the_primary_injects_nothing() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());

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

    // The primary receives exactly what the environment of the run holds, as
    // under v0.6.1: nothing is injected.
    assert_eq!(
        printed,
        ambient_port(),
        "the primary must not receive an injected PORT"
    );
    assert_eq!(published[0].host_port, DECLARED_PORT);
    assert_eq!(published[0].container_port, DECLARED_PORT);
}

#[tokio::test]
async fn a_fork_process_without_a_port_gets_nothing() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());

    let id = runtime
        .start(&spec(fork(), None), LOOPBACK)
        .await
        .expect("the process starts");
    let printed = printed_port(&runtime, &id).await;
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    assert_eq!(printed, ambient_port());
    assert!(published.is_empty());
}

#[tokio::test]
async fn a_process_that_ignores_port_fails_with_a_hint() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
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
    let runtime = fast_runtime(root.path());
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
    let runtime = fast_runtime(root.path());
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

#[cfg(unix)]
fn exit_command() -> Vec<String> {
    vec!["sh".to_owned(), "-c".to_owned(), "exit 1".to_owned()]
}

#[cfg(windows)]
fn exit_command() -> Vec<String> {
    vec!["cmd".to_owned(), "/C".to_owned(), "exit 1".to_owned()]
}

/// Not loopback and not ours: a connection attempt to it never completes.
const UNREACHABLE_GATEWAY: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

#[tokio::test]
async fn a_process_on_loopback_is_healthy_when_the_bind_address_is_a_gateway() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let id = runtime
        .start(&spec(fork(), Some(DECLARED_PORT)), UNREACHABLE_GATEWAY)
        .await
        .expect("the fork process starts");
    let reserved = runtime.published_ports(&id).expect("ports are known")[0].host_port;
    // Most dev servers honour PORT and bind 127.0.0.1, whatever the daemon says.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, reserved)).expect("port is free");

    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        runtime.wait_listening(&id, Duration::from_secs(3)),
    )
    .await
    .expect("the probe stays within its deadline");
    drop(listener);
    stop(&runtime, &id).await;

    outcome.expect("a listener on the loopback is healthy");
}

#[tokio::test]
async fn a_filtered_address_cannot_overrun_the_deadline() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let id = runtime
        .start(&spec(fork(), Some(DECLARED_PORT)), UNREACHABLE_GATEWAY)
        .await
        .expect("the fork process starts");

    let started = std::time::Instant::now();
    let outcome = runtime
        .wait_listening(&id, Duration::from_millis(300))
        .await;
    stop(&runtime, &id).await;

    assert!(outcome.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "a connection attempt must not outlive the deadline: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_fork_process_that_exits_carries_the_port_hint() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let mut exiting = spec(fork(), Some(DECLARED_PORT));
    exiting.command = exit_command();
    let id = runtime
        .start(&exiting, LOOPBACK)
        .await
        .expect("the process starts");
    let reserved = runtime.published_ports(&id).expect("ports are known")[0].host_port;

    let outcome = runtime.wait_listening(&id, Duration::from_secs(2)).await;
    stop(&runtime, &id).await;

    let message = outcome
        .expect_err("an exited process is not healthy")
        .to_string();
    assert!(
        message.contains(&format!("PORT={reserved}")),
        "the exit names PORT and the expected port: {message}"
    );
    assert!(message.contains("exited"), "{message}");
}

#[tokio::test]
async fn a_lost_reserved_port_is_replaced_before_the_process_is_started() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port is held");
    let taken = held.local_addr().expect("address is known").port();
    let mut reservations = vec![taken, reserve_free_port()].into_iter();

    let id = runtime
        .start_reserving(&spec(fork(), Some(DECLARED_PORT)), LOOPBACK, || {
            Ok(reservations.next().expect("a port is left"))
        })
        .await
        .expect("the second port is free");
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    assert_ne!(published[0].host_port, taken);
}

#[tokio::test]
async fn three_lost_reserved_ports_give_up() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port is held");
    let taken = held.local_addr().expect("address is known").port();

    let error = runtime
        .start_reserving(&spec(fork(), Some(DECLARED_PORT)), LOOPBACK, || Ok(taken))
        .await
        .expect_err("every port is taken");

    assert!(matches!(
        error,
        RuntimeError::ProcessPortUnavailable { attempts: 3, .. }
    ));
}

fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port is bound");
    listener.local_addr().expect("address is known").port()
}

#[tokio::test]
async fn a_pinned_port_is_reserved_exactly() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let pinned = reserve_free_port();
    let mut restarted = spec(fork(), Some(DECLARED_PORT));
    restarted.pinned_port = Some(pinned);

    let id = runtime
        .start(&restarted, LOOPBACK)
        .await
        .expect("the pinned port is free");
    let published = runtime.published_ports(&id).expect("ports are known");
    let printed = printed_port(&runtime, &id).await;
    stop(&runtime, &id).await;

    assert_eq!(published[0].host_port, pinned);
    assert_eq!(published[0].container_port, DECLARED_PORT);
    assert_eq!(printed, pinned.to_string(), "PORT carries the pinned port");
}

/// The dependants of the process hold its previous port. Another one would
/// leave them talking to whichever program holds the old one.
#[tokio::test]
async fn a_pinned_port_taken_by_another_program_fails_closed() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port is held");
    let taken = held.local_addr().expect("address is known").port();
    let mut restarted = spec(fork(), Some(DECLARED_PORT));
    restarted.pinned_port = Some(taken);

    let error = runtime
        .start(&restarted, LOOPBACK)
        .await
        .expect_err("the port is gone, so is the start");

    match error {
        RuntimeError::ProcessPinnedPortUnavailable { port, .. } => assert_eq!(port, taken),
        other => panic!("expected ProcessPinnedPortUnavailable, got {other:?}"),
    }
    assert!(
        runtime
            .published_ports(&ResourceId::new(restarted.name.clone()))
            .is_err(),
        "nothing is supervised after a refused start"
    );
}

#[tokio::test]
async fn the_primary_ignores_a_pinned_port() {
    let root = tempfile::tempdir().expect("state root");
    let runtime = fast_runtime(root.path());
    let mut primary = spec(InstanceScope::primary("reserve"), Some(DECLARED_PORT));
    primary.pinned_port = Some(reserve_free_port());

    let id = runtime
        .start(&primary, LOOPBACK)
        .await
        .expect("the primary starts");
    let published = runtime.published_ports(&id).expect("ports are known");
    stop(&runtime, &id).await;

    assert_eq!(published[0].host_port, DECLARED_PORT);
}

/// Writes its own number to the file named by `PIDFILE`, then stays alive
/// without ever listening.
#[cfg(unix)]
fn write_pid_command() -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        "echo $$ > \"$PIDFILE\"; sleep 30".to_owned(),
    ]
}

#[cfg(windows)]
fn write_pid_command() -> Vec<String> {
    vec![
        "powershell".to_owned(),
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-Command".to_owned(),
        "[IO.File]::WriteAllText($env:PIDFILE, [string]$PID); Start-Sleep -Seconds 30".to_owned(),
    ]
}

async fn recorded_number(file: &std::path::Path) -> u32 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(file)
            && let Ok(number) = text.trim().parse::<u32>()
        {
            return number;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the process never wrote its number"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn is_running(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(pid)
        .is_some_and(|process| !matches!(process.status(), ProcessStatus::Zombie))
}

fn kill_tree(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
    }
}

/// `start` waits up to a minute for a fork process to listen. An interruption
/// during that wait, Ctrl+C or an abandoned future, must not leave the process
/// behind: nothing has registered it yet, so nothing could ever stop it.
#[tokio::test]
async fn a_cancelled_fork_process_start_leaves_no_process() {
    let root = tempfile::tempdir().expect("state root");
    let pid_file = root.path().join("pid");
    let runtime = ProcessRuntime::new(root.path());
    let mut cancelled = spec(fork(), Some(DECLARED_PORT));
    cancelled.command = write_pid_command();
    cancelled
        .env
        .insert("PIDFILE".to_owned(), pid_file.display().to_string());

    let pid = tokio::select! {
        outcome = runtime.start(&cancelled, LOOPBACK) => {
            panic!("a process that never listens must keep the start waiting: {outcome:?}")
        }
        pid = recorded_number(&pid_file) => pid,
    };
    // The start future was dropped by the select above.

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while is_running(pid) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let survived = is_running(pid);
    kill_tree(pid);

    assert!(
        !survived,
        "the process {pid} outlived the cancelled start that spawned it"
    );
}
