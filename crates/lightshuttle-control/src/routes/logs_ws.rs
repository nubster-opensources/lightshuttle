//! `GET /ws/logs/:name`: stream container logs over a WebSocket.

use std::time::SystemTime;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleHandleError, LogChunk, LogChunkStream, LogStream,
};
use serde::Serialize;
use tracing::warn;

use crate::error::{ApiError, ApiErrorBody};
use crate::runtime_message::{ErrorChain, public_message};
use crate::state::ControlState;

/// Wire shape of a single log frame.
#[derive(Debug, Serialize)]
struct LogFrame<'a> {
    /// Source stream of the chunk: `"stdout"` or `"stderr"`.
    stream: &'static str,
    /// Wall-clock timestamp seconds since UNIX epoch.
    ts_secs: u64,
    /// Sub-second component, nanoseconds in `0..1_000_000_000`.
    ts_nanos: u32,
    /// Best-effort UTF-8 decoding of the chunk bytes.
    data: &'a str,
}

/// Axum handler upgrading the request to a WebSocket.
#[utoipa::path(
    get,
    path = "/ws/logs/{name}",
    tag = "websocket",
    summary = "Stream the logs of a resource",
    description = "WebSocket upgrade. Each text frame is a JSON object with `stream` (`stdout` or `stderr`), \
`ts_secs`, `ts_nanos` and `data`. An unknown resource is reported after the upgrade by a close frame \
(code 1003), not by an HTTP status. OpenAPI cannot describe the messages: `docs/spec/control-api.md` \
is the reference.",
    params(
        ("name" = String, Path, description = "Manifest-declared resource name")
    ),
    responses(
        (status = 101, description = "Switching Protocols: the connection is now a WebSocket"),
        (status = 503, description = "Too many open WebSocket connections", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
pub(crate) async fn logs_ws<H>(
    ws: WebSocketUpgrade,
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Response
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let Some(permit) = state.websocket_slots.try_acquire() else {
        return ApiError::too_many_websockets().into_response();
    };
    ws.on_upgrade(move |socket| async move {
        let _permit = permit;
        handle_socket(socket, state.handle, name).await;
    })
}

/// Drive the WebSocket lifecycle: open upstream stream, forward chunks
/// as text frames, react to client close, exit cleanly on upstream
/// EOF.
async fn handle_socket<H>(mut socket: WebSocket, handle: H, name: String)
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let mut stream = match handle.logs(&name, true).await {
        Ok(s) => s,
        Err(LifecycleHandleError::UnknownResource(_)) => {
            send_close(
                &mut socket,
                close_code::UNSUPPORTED,
                format!("unknown resource: {name}"),
            )
            .await;
            return;
        }
        Err(LifecycleHandleError::Runtime(err)) => {
            warn!(error = %ErrorChain(&err), resource = %name, "log stream could not be opened");
            send_close(
                &mut socket,
                close_code::ERROR,
                public_message(&err).to_owned(),
            )
            .await;
            return;
        }
        Err(err) => {
            send_close(&mut socket, close_code::ERROR, err.to_string()).await;
            return;
        }
    };

    forward(&mut socket, &mut stream).await;

    // Normal close once upstream is drained or client went away.
    let _ = socket.send(Message::Close(None)).await;
}

/// Pump one frame per upstream chunk until either side closes. Returns
/// when the upstream stream is exhausted, the client sends a close
/// message or any send/recv fails.
async fn forward(socket: &mut WebSocket, stream: &mut LogChunkStream) {
    loop {
        tokio::select! {
            chunk = stream.next() => match chunk {
                Some(Ok(chunk)) => {
                    let text = encode_frame(&chunk);
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        return; // client disconnected mid-send
                    }
                }
                Some(Err(err)) => {
                    warn!(error = %ErrorChain(&err), "upstream log stream error");
                    return;
                }
                None => return, // upstream EOF
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {} // ignore pings/pongs/text/binary from client
            }
        }
    }
}

/// JSON-encode one chunk into the wire frame shape.
fn encode_frame(chunk: &LogChunk) -> String {
    let (secs, nanos) = chunk
        .timestamp
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    let data = String::from_utf8_lossy(&chunk.bytes);
    let frame = LogFrame {
        stream: match chunk.stream {
            LogStream::Stdout => "stdout",
            LogStream::Stderr => "stderr",
        },
        ts_secs: secs,
        ts_nanos: nanos,
        data: data.as_ref(),
    };
    serde_json::to_string(&frame).unwrap_or_else(|_| String::from("{}"))
}

/// Send a close frame with a custom code and reason, swallowing send
/// errors so the caller can return cleanly.
async fn send_close(socket: &mut WebSocket, code: u16, reason: String) {
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    let _ = socket.send(frame).await;
}
