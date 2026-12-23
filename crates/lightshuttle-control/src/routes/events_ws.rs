//! `GET /ws/events`: broadcast lifecycle events as JSON text frames.

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade, close_code};
use axum::response::{IntoResponse, Response};
use lightshuttle_runtime::{LifecycleEvent, LifecycleHandle};
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::broadcast::error::RecvError;
use tracing::warn;

use crate::error::{ApiError, ApiErrorBody};
use crate::state::ControlState;

/// Close reason sent to a subscriber that fell behind and lost events.
const LAGGED_CLOSE_REASON: &str = "subscriber lagged; reconnect";

/// Axum handler upgrading the request to a WebSocket on the lifecycle
/// event broadcast.
#[utoipa::path(
    get,
    path = "/ws/events",
    tag = "websocket",
    summary = "Stream lifecycle events",
    description = "WebSocket upgrade. Each text frame is a JSON lifecycle event. A subscriber that falls \
behind is closed and must reconnect. OpenAPI cannot describe the messages: \
`docs/spec/control-api.md` is the reference.",
    responses(
        (status = 101, description = "Switching Protocols: the connection is now a WebSocket"),
        (status = 503, description = "Too many open WebSocket connections", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
pub(crate) async fn events_ws<H>(
    ws: WebSocketUpgrade,
    State(state): State<ControlState<H>>,
) -> Response
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let Some(permit) = state.websocket_slots.try_acquire() else {
        return ApiError::too_many_websockets().into_response();
    };
    let receiver = state.handle.subscribe_events();
    ws.on_upgrade(move |socket| handle_socket(socket, receiver, permit))
}

/// Pump every event received from the broadcast as a JSON text frame.
///
/// The `permit` keeps the websocket slot taken until the socket task ends.
/// A subscriber that lags is closed at once: it lost events, so keeping it
/// connected would let it believe its stream is complete.
async fn handle_socket(
    mut socket: WebSocket,
    mut receiver: tokio::sync::broadcast::Receiver<LifecycleEvent>,
    permit: OwnedSemaphorePermit,
) {
    let _permit = permit;
    loop {
        tokio::select! {
            recv = receiver.recv() => match recv {
                Ok(event) => {
                    let text = match serde_json::to_string(&event) {
                        Ok(s) => s,
                        Err(err) => {
                            warn!(error = %err, "failed to serialise lifecycle event");
                            continue;
                        }
                    };
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        return;
                    }
                }
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(skipped)) => {
                    warn!(skipped, "events websocket subscriber lagged; closing it");
                    let _ = socket
                        .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                            code: close_code::AGAIN,
                            reason: LAGGED_CLOSE_REASON.into(),
                        })))
                        .await;
                    return;
                }
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            }
        }
    }

    let _ = socket
        .send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code: close_code::NORMAL,
            reason: "stream ended".into(),
        })))
        .await;
}
