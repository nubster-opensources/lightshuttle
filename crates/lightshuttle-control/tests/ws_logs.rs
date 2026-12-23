//! Integration tests for `GET /ws/logs/:name`.

mod common;

use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use futures::stream::{self, Stream, StreamExt};
use lightshuttle_control::{ControlServer, ControlState, bind};
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunk, LogChunkStream, LogStream,
    ResourceView, RuntimeError,
};
use tokio::sync::{broadcast, oneshot};
use tokio_tungstenite::tungstenite::Message;

/// In-memory handle whose `logs()` returns a finite stream of three
/// canned chunks for known resources.
#[derive(Clone, Default)]
struct StubHandle;

impl LifecycleHandle for StubHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(Vec::new())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    async fn restart(&self, _name: &str) -> Result<(), LifecycleHandleError> {
        Err(LifecycleHandleError::NotSupported("restart"))
    }

    async fn logs(
        &self,
        name: &str,
        _follow: bool,
    ) -> Result<LogChunkStream, LifecycleHandleError> {
        if name != "cache" {
            return Err(LifecycleHandleError::UnknownResource(name.to_owned()));
        }
        let chunks = vec![
            make_chunk(LogStream::Stdout, b"hello\n"),
            make_chunk(LogStream::Stderr, b"warning\n"),
            make_chunk(LogStream::Stdout, b"goodbye\n"),
        ];
        let stream: Pin<Box<dyn Stream<Item = Result<LogChunk, RuntimeError>> + Send>> =
            Box::pin(stream::iter(chunks).map(Ok));
        Ok(stream)
    }

    fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        let (_tx, rx) = broadcast::channel(1);
        rx
    }
}

fn make_chunk(stream: LogStream, bytes: &[u8]) -> LogChunk {
    LogChunk {
        stream,
        timestamp: SystemTime::UNIX_EPOCH,
        bytes: bytes.to_vec(),
    }
}

/// Spawn the server on a random localhost port and return the bound
/// URL plus a shutdown trigger.
async fn spawn_server() -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let state = ControlState::new("demo", StubHandle, common::access());
    let server = ControlServer::new(state);
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = server
            .serve(listener, async move {
                let _ = rx.await;
            })
            .await;
    });
    let url = format!("ws://{addr}/ws/logs/{{name}}");
    (url, tx, task)
}

#[tokio::test]
async fn streams_three_text_frames_for_known_resource() {
    let (template, shutdown_tx, task) = spawn_server().await;
    let url = template.replace("{name}", "cache");

    let (mut socket, _resp) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(common::authorized_handshake(&url)),
    )
    .await
    .expect("connect timeout")
    .expect("connect");

    let mut texts: Vec<String> = Vec::new();
    while let Some(msg) = socket.next().await {
        match msg.expect("recv") {
            Message::Text(t) => texts.push(t.to_string()),
            Message::Close(_) => break,
            _ => {}
        }
        if texts.len() >= 3 {
            // Read the trailing close frame.
            let _ = socket.next().await;
            break;
        }
    }

    assert!(
        texts.len() >= 3,
        "expected at least 3 text frames, got {}",
        texts.len()
    );
    let first: serde_json::Value = serde_json::from_str(&texts[0]).expect("frame 0 is valid JSON");
    assert_eq!(first["stream"], "stdout");
    assert_eq!(first["data"], "hello\n");
    let second: serde_json::Value = serde_json::from_str(&texts[1]).expect("frame 1 is valid JSON");
    assert_eq!(second["stream"], "stderr");
    assert_eq!(second["data"], "warning\n");

    let _ = shutdown_tx.send(());
    let _ = task.await;
}

#[tokio::test]
async fn unknown_resource_closes_with_code_1003() {
    let (template, shutdown_tx, task) = spawn_server().await;
    let url = template.replace("{name}", "nope");

    let (mut socket, _resp) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(common::authorized_handshake(&url)),
    )
    .await
    .expect("connect timeout")
    .expect("connect");

    let mut close_seen: Option<(u16, String)> = None;
    while let Some(msg) = socket.next().await {
        if let Message::Close(Some(frame)) = msg.expect("recv") {
            close_seen = Some((frame.code.into(), frame.reason.to_string()));
            break;
        }
    }

    let (code, reason) = close_seen.expect("close frame received");
    assert_eq!(code, 1003);
    assert!(
        reason.contains("nope"),
        "reason should mention resource name, got: {reason}"
    );

    let _ = shutdown_tx.send(());
    let _ = task.await;
}

/// Handle of a resource that is stopped at first and started later, the way
/// an on-demand resource is: its logs exist only once it has started, and
/// then replay from its first line.
#[derive(Clone, Default)]
struct LateStartHandle {
    started: Arc<AtomicBool>,
}

impl LifecycleHandle for LateStartHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(Vec::new())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    async fn restart(&self, _name: &str) -> Result<(), LifecycleHandleError> {
        Err(LifecycleHandleError::NotSupported("restart"))
    }

    async fn logs(
        &self,
        name: &str,
        _follow: bool,
    ) -> Result<LogChunkStream, LifecycleHandleError> {
        if name != "job" {
            return Err(LifecycleHandleError::UnknownResource(name.to_owned()));
        }
        if !self.started.load(Ordering::SeqCst) {
            return Err(LifecycleHandleError::Runtime(RuntimeError::InvalidSpec(
                "resource `job` is not running".to_owned(),
            )));
        }
        let chunks = vec![
            make_chunk(LogStream::Stdout, b"first line\n"),
            make_chunk(LogStream::Stdout, b"second line\n"),
        ];
        let stream: Pin<Box<dyn Stream<Item = Result<LogChunk, RuntimeError>> + Send>> =
            Box::pin(stream::iter(chunks).map(Ok));
        Ok(stream)
    }

    fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        let (_tx, rx) = broadcast::channel(1);
        rx
    }
}

#[tokio::test]
async fn ws_logs_of_on_demand_resource_shows_first_line() {
    let handle = LateStartHandle::default();
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let server = ControlServer::new(ControlState::new("demo", handle.clone(), common::access()));
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = server
            .serve(listener, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    let url = format!("ws://{addr}/ws/logs/job");

    // While the resource is stopped the stream has nothing to show.
    let (mut early, _resp) = tokio_tungstenite::connect_async(common::authorized_handshake(&url))
        .await
        .expect("connect while stopped");
    let mut early_texts = 0;
    while let Some(msg) = early.next().await {
        match msg.expect("recv") {
            Message::Text(_) => early_texts += 1,
            Message::Close(_) => break,
            _ => {}
        }
    }
    assert_eq!(early_texts, 0, "a stopped resource has no logs");

    // Started after the server booted: the stream replays from line one.
    handle.started.store(true, Ordering::SeqCst);
    let (mut socket, _resp) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(common::authorized_handshake(&url)),
    )
    .await
    .expect("connect timeout")
    .expect("connect");
    let first = loop {
        match socket.next().await.expect("a frame arrives").expect("recv") {
            Message::Text(text) => break text.to_string(),
            Message::Close(_) => panic!("closed before the first line"),
            _ => {}
        }
    };
    let frame: serde_json::Value = serde_json::from_str(&first).expect("frame is valid JSON");
    assert_eq!(frame["data"], "first line\n");

    let _ = shutdown_tx.send(());
    let _ = task.await;
}

// Arc usage check to silence dead_code lints if any field above goes
// unused as the surface evolves.
#[allow(dead_code)]
fn _kept_for_future_arc_handles(_a: Arc<u8>) {}

// ---- websocket cap and public runtime messages ---------------------------------

type ClientSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Handle whose log stream and event channel both stay open until the client
/// leaves, so every socket it serves holds its slot for as long as the test
/// wants.
#[derive(Clone)]
struct OpenEndedHandle {
    events: broadcast::Sender<LifecycleEvent>,
}

impl LifecycleHandle for OpenEndedHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(Vec::new())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    async fn restart(&self, _name: &str) -> Result<(), LifecycleHandleError> {
        Err(LifecycleHandleError::NotSupported("restart"))
    }

    async fn logs(
        &self,
        _name: &str,
        _follow: bool,
    ) -> Result<LogChunkStream, LifecycleHandleError> {
        let stream: Pin<Box<dyn Stream<Item = Result<LogChunk, RuntimeError>> + Send>> =
            Box::pin(stream::pending());
        Ok(stream)
    }

    fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        self.events.subscribe()
    }
}

/// Serve a control plane capped at `limit` websockets and return its address.
async fn spawn_limited_server(
    limit: usize,
) -> (
    SocketAddr,
    broadcast::Sender<LifecycleEvent>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (events, _unused) = broadcast::channel(16);
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let state = ControlState::new(
        "demo",
        OpenEndedHandle {
            events: events.clone(),
        },
        common::access(),
    )
    .with_websocket_limit(limit);
    let server = ControlServer::new(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = server
            .serve(listener, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    (addr, events, shutdown_tx, task)
}

async fn connect(url: &str) -> Result<ClientSocket, tokio_tungstenite::tungstenite::Error> {
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio_tungstenite::connect_async(common::authorized_handshake(url)),
    )
    .await
    .expect("connect timeout")
    .map(|(socket, _response)| socket)
}

#[tokio::test]
async fn websockets_beyond_the_limit_are_refused_with_503() {
    let (addr, _events, shutdown_tx, task) = spawn_limited_server(2).await;

    let _logs = connect(&format!("ws://{addr}/ws/logs/cache"))
        .await
        .expect("first websocket connects");
    let _events_socket = connect(&format!("ws://{addr}/ws/events"))
        .await
        .expect("second websocket connects");

    for url in [
        format!("ws://{addr}/ws/logs/cache"),
        format!("ws://{addr}/ws/events"),
    ] {
        match connect(&url).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status().as_u16(), 503, "for {url}");
            }
            Err(other) => panic!("expected an HTTP refusal for {url}, got {other}"),
            Ok(_) => panic!("the websocket beyond the limit was accepted for {url}"),
        }
    }

    let _ = shutdown_tx.send(());
    let _ = task.await;
}

#[tokio::test]
async fn a_closed_websocket_frees_its_slot() {
    let (addr, _events, shutdown_tx, task) = spawn_limited_server(2).await;
    let url = format!("ws://{addr}/ws/logs/cache");

    let mut first = connect(&url).await.expect("first websocket connects");
    let _second = connect(&format!("ws://{addr}/ws/events"))
        .await
        .expect("second websocket connects");
    assert!(
        connect(&url).await.is_err(),
        "the third websocket must be refused while two are open"
    );

    first.close(None).await.expect("close handshake starts");
    while tokio::time::timeout(Duration::from_secs(2), first.next())
        .await
        .expect("the closed socket drains before the timeout")
        .is_some()
    {}

    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        if connect(&url).await.is_ok() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the slot was not freed within one second"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = shutdown_tx.send(());
    let _ = task.await;
}

const SENTINEL_PATH: &str = "/sentinel/registry/path.json";
const SENTINEL_REASON: &str = "sentinel-reason-detail";

/// Handle whose `logs()` always fails with a runtime error carrying a host
/// path and a reason that must never reach a client.
#[derive(Clone)]
struct RegistryFailureHandle;

impl LifecycleHandle for RegistryFailureHandle {
    async fn list(&self) -> Result<Vec<ResourceView>, LifecycleHandleError> {
        Ok(Vec::new())
    }

    async fn get(&self, name: &str) -> Result<ResourceView, LifecycleHandleError> {
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    async fn restart(&self, _name: &str) -> Result<(), LifecycleHandleError> {
        Err(LifecycleHandleError::NotSupported("restart"))
    }

    async fn logs(
        &self,
        _name: &str,
        _follow: bool,
    ) -> Result<LogChunkStream, LifecycleHandleError> {
        Err(LifecycleHandleError::Runtime(
            RuntimeError::ProcessRegistry {
                path: SENTINEL_PATH.to_owned(),
                reason: SENTINEL_REASON.to_owned(),
            },
        ))
    }

    fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        let (_tx, rx) = broadcast::channel(1);
        rx
    }
}

#[tokio::test]
async fn a_runtime_failure_closes_the_log_stream_with_the_public_message() {
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let server = ControlServer::new(ControlState::new(
        "demo",
        RegistryFailureHandle,
        common::access(),
    ));
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = server
            .serve(listener, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let mut socket = connect(&format!("ws://{addr}/ws/logs/api"))
        .await
        .expect("connect");
    let close = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(message) = socket.next().await {
            if let Message::Close(frame) = message.expect("recv") {
                return frame;
            }
        }
        None
    })
    .await
    .expect("a close frame arrives before the timeout")
    .expect("the close frame carries a code");

    assert_eq!(u16::from(close.code), 1011);
    assert_eq!(
        close.reason.as_str(),
        "the runtime operation failed; see the lightshuttle up logs for details"
    );
    assert!(!close.reason.contains(SENTINEL_PATH));
    assert!(!close.reason.contains(SENTINEL_REASON));

    let _ = shutdown_tx.send(());
    let _ = task.await;
}
