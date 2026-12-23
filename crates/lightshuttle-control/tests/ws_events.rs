//! Integration tests for `GET /ws/events`.

mod common;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use futures::StreamExt;
use lightshuttle_control::{ControlServer, ControlState, bind};
use lightshuttle_runtime::{
    LifecycleEvent, LifecycleHandle, LifecycleHandleError, LogChunkStream, ResourceView,
};
use tokio::sync::{broadcast, oneshot};
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(2);

/// Handle whose event channel is owned by the test, so the test decides when
/// events are sent and how many fit before a subscriber lags.
#[derive(Clone)]
struct EventHandle {
    sender: broadcast::Sender<LifecycleEvent>,
}

impl LifecycleHandle for EventHandle {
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
        Err(LifecycleHandleError::UnknownResource(name.to_owned()))
    }

    fn subscribe_events(&self) -> broadcast::Receiver<LifecycleEvent> {
        self.sender.subscribe()
    }
}

fn started(name: &str) -> LifecycleEvent {
    LifecycleEvent::ResourceStarted {
        name: name.to_owned(),
        container_id: "id".to_owned(),
    }
}

/// Serve the control plane on a random loopback port, with an event channel
/// of the given capacity kept by the caller.
async fn spawn_server(
    capacity: usize,
) -> (
    String,
    broadcast::Sender<LifecycleEvent>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (sender, _unused) = broadcast::channel(capacity);
    let listener = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let state = ControlState::new(
        "demo",
        EventHandle {
            sender: sender.clone(),
        },
        common::access(),
    );
    let server = ControlServer::new(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = server
            .serve(listener, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    (format!("ws://{addr}/ws/events"), sender, shutdown_tx, task)
}

#[tokio::test]
async fn a_lagging_subscriber_is_closed_with_try_again_later() {
    let (url, sender, shutdown_tx, task) = spawn_server(1).await;

    let (mut socket, _response) = tokio::time::timeout(
        WAIT,
        tokio_tungstenite::connect_async(common::authorized_handshake(&url)),
    )
    .await
    .expect("connect timeout")
    .expect("connect");

    // No await between the sends: the server task cannot run, so its receiver
    // is behind by two events when it first reads.
    for name in ["a", "b", "c"] {
        let _ = sender.send(started(name));
    }

    let close = tokio::time::timeout(WAIT, async {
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

    assert_eq!(u16::from(close.code), 1013);
    assert_eq!(close.reason.as_str(), "subscriber lagged; reconnect");

    let _ = shutdown_tx.send(());
    let _ = task.await;
}

#[tokio::test]
async fn a_subscriber_that_keeps_up_receives_every_event() {
    let (url, sender, shutdown_tx, task) = spawn_server(16).await;

    let (mut socket, _response) = tokio::time::timeout(
        WAIT,
        tokio_tungstenite::connect_async(common::authorized_handshake(&url)),
    )
    .await
    .expect("connect timeout")
    .expect("connect");

    for name in ["a", "b", "c"] {
        let _ = sender.send(started(name));
        let message = tokio::time::timeout(WAIT, socket.next())
            .await
            .expect("an event arrives before the timeout")
            .expect("the stream is open")
            .expect("recv");
        let Message::Text(text) = message else {
            panic!("expected a text frame, got {message:?}");
        };
        let frame: serde_json::Value = serde_json::from_str(text.as_str()).expect("valid JSON");
        assert!(
            frame.to_string().contains(name),
            "frame should name the resource `{name}`, got {frame}"
        );
    }

    let _ = shutdown_tx.send(());
    let _ = task.await;
}
