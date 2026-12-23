//! `POST /api/shutdown`.

use axum::extract::State;
use axum::http::StatusCode;
use lightshuttle_runtime::{LifecycleHandle, ShutdownSignal};
use tokio::sync::mpsc::error::TrySendError;

use crate::error::{ApiError, ApiErrorBody};
use crate::state::ControlState;

/// `POST /api/shutdown`: ask the supervisor to tear the stack down and exit.
///
/// Returns as soon as the request is recorded. The control plane goes away
/// with the supervisor, so the end shows as a refused connection.
#[utoipa::path(
    post,
    path = "/api/shutdown",
    tag = "supervisor",
    summary = "Stop the stack and its supervisor",
    description = "Same teardown as Ctrl-C on `lightshuttle up`. A second request during the teardown \
skips the grace that remains.",
    responses(
        (status = 202, description = "The shutdown is requested"),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
        (status = 501, description = "The embedder of the control plane does not accept shutdown requests", body = ApiErrorBody),
    ),
)]
pub(crate) async fn shutdown<H>(
    State(state): State<ControlState<H>>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let requester = state
        .shutdown
        .as_ref()
        .ok_or_else(|| ApiError::not_supported("shutdown"))?;
    match requester.try_send(ShutdownSignal::Requested) {
        // Full: enough requests wait already. Closed: the teardown is over.
        Ok(()) | Err(TrySendError::Full(_) | TrySendError::Closed(_)) => Ok(StatusCode::ACCEPTED),
    }
}
