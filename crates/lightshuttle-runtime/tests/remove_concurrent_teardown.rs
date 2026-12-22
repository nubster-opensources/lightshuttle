//! A `down` racing the supervisor teardown meets a daemon that answers 409
//! (removal already in progress) to a container removal. The container is
//! going away, so that is a success, not a failure. Networks and volumes are
//! unchanged: a refusal there means the resource still exists.
//!
//! These tests talk to a loopback fake daemon, so they need no Docker.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lightshuttle_runtime::{
    DockerRuntime, InstanceScope, LABEL_PROJECT, LABEL_RESOURCE, ResourceRuntime, RuntimeError,
    SweepPolicy, sweep_instance,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The scope every removal in this file is asked on.
fn scope() -> InstanceScope {
    InstanceScope::primary("demo")
}

type Handler = Arc<dyn Fn(&str, &str) -> (u16, String) + Send + Sync>;

fn message_body(message: &str) -> String {
    format!(r#"{{"message":"{message}"}}"#)
}

/// Starts a loopback HTTP server that answers each request with what
/// `handler` returns for its method and path, and returns its address.
async fn fake_daemon_routing(handler: Handler) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 2048];
                while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(count) => buffer.extend_from_slice(&chunk[..count]),
                    }
                }
                let text = String::from_utf8_lossy(&buffer).into_owned();
                let mut parts = text.lines().next().unwrap_or_default().split(' ');
                let method = parts.next().unwrap_or_default();
                let path = parts.next().unwrap_or_default();
                let (status, body) = handler(method, path);
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    address
}

/// Starts a loopback HTTP server that answers every request with `status`
/// and a JSON `{"message": ...}` body, and returns the client address.
async fn fake_daemon_answering(status: u16) -> SocketAddr {
    fake_daemon_routing(Arc::new(move |_, _| (status, message_body("scripted")))).await
}

/// The inspect answer of a container owned by the primary `demo` instance.
fn owned_inspect_body() -> String {
    format!(
        r#"{{"Id":"abc123","Name":"/lightshuttle_otel","Config":{{"Labels":{{"{LABEL_PROJECT}":"demo"}}}}}}"#
    )
}

/// Starts a daemon whose container is owned by `demo` and whose removal
/// answers `status`, so `remove` reaches the delete stage.
async fn fake_daemon_failing_delete(status: u16) -> SocketAddr {
    fake_daemon_routing(Arc::new(move |method, _| match method {
        "GET" => (200, owned_inspect_body()),
        _ => (status, message_body("scripted")),
    }))
    .await
}

/// A `DockerRuntime` whose client talks to `address`.
fn runtime_against(address: SocketAddr) -> DockerRuntime {
    let client = bollard::Docker::connect_with_http(
        &format!("http://{address}"),
        5,
        bollard::API_DEFAULT_VERSION,
    )
    .expect("client for the fake daemon");
    DockerRuntime::from_client(client)
}

#[tokio::test]
async fn remove_succeeds_when_the_daemon_answers_409() {
    let runtime = runtime_against(fake_daemon_failing_delete(409).await);
    let outcome = runtime.remove("lightshuttle_otel", &scope()).await;
    assert!(
        outcome.is_ok(),
        "409 means already being removed: {outcome:?}"
    );
}

#[tokio::test]
async fn remove_succeeds_when_the_daemon_answers_404() {
    let runtime = runtime_against(fake_daemon_failing_delete(404).await);
    let outcome = runtime.remove("lightshuttle_otel", &scope()).await;
    assert!(outcome.is_ok(), "404 means already gone: {outcome:?}");
}

#[tokio::test]
async fn remove_still_fails_when_the_daemon_answers_500() {
    let runtime = runtime_against(fake_daemon_failing_delete(500).await);
    match runtime.remove("lightshuttle_otel", &scope()).await {
        Err(RuntimeError::Remove { name, .. }) => assert_eq!(name, "lightshuttle_otel"),
        other => panic!("expected RuntimeError::Remove, got {other:?}"),
    }
}

#[tokio::test]
async fn sweep_is_clean_when_a_concurrent_teardown_wins_the_removal() {
    let listings = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&listings);
    let handler: Handler = Arc::new(move |method, path| match method {
        "GET" if path.contains("/containers/abc123/json") => (200, owned_inspect_body()),
        "GET" if path.contains("/containers/json") => {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                let body = format!(
                    r#"[{{"Id":"abc123","State":"running","Labels":{{"{LABEL_PROJECT}":"demo","{LABEL_RESOURCE}":"otel"}}}}]"#
                );
                (200, body)
            } else {
                (200, "[]".to_owned())
            }
        }
        "POST" if path.contains("/stop") => (304, String::new()),
        "DELETE" if path.contains("/containers/") => (409, message_body("removal in progress")),
        _ => (404, message_body("no such object")),
    });
    let runtime = runtime_against(fake_daemon_routing(handler).await);
    let policy = SweepPolicy {
        grace: Duration::from_secs(1),
        max_passes: NonZeroU32::new(3).expect("non-zero"),
        settle_delay: Duration::ZERO,
    };

    let report = sweep_instance(&runtime, &InstanceScope::primary("demo"), policy).await;

    assert!(report.is_clean(), "failures: {:?}", report.failures);
    assert_eq!(report.removed_resources, vec!["otel".to_owned()]);
}

#[tokio::test]
async fn a_network_still_present_is_not_treated_as_removed() {
    let handler: Handler = Arc::new(|method, path| match method {
        "GET" if path.contains("/networks/") => (
            200,
            format!(r#"{{"Name":"n","Labels":{{"{LABEL_PROJECT}":"demo"}}}}"#),
        ),
        "DELETE" if path.contains("/networks/") => (409, message_body("has active endpoints")),
        _ => (404, message_body("no such object")),
    });
    let runtime = runtime_against(fake_daemon_routing(handler).await);
    let outcome = runtime.teardown_instance_network(&scope()).await;
    assert!(
        matches!(outcome, Err(RuntimeError::NetworkRemove { .. })),
        "a network that still exists is a failure: {outcome:?}"
    );
}

#[tokio::test]
async fn a_volume_in_use_is_not_treated_as_removed() {
    let runtime = runtime_against(fake_daemon_answering(409).await);
    let outcome = runtime.remove_volume("lightshuttle_data").await;
    assert!(
        matches!(outcome, Err(RuntimeError::RemoveVolume { .. })),
        "a volume in use still exists: {outcome:?}"
    );
}
