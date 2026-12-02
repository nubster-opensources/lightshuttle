//! `GET /api/resources`, `GET /api/resources/:name`,
//! `POST /api/resources/:name/restart`, `POST /api/resources/:name/start`
//! and `POST /api/resources/:name/stop`.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use lightshuttle_runtime::{LifecycleHandle, Operation, ResourceView};
use serde::Deserialize;

use crate::error::ApiError;
use crate::state::ControlState;

/// `GET /api/resources`: list every resource managed by the stack.
pub(crate) async fn list_resources<H>(
    State(state): State<ControlState<H>>,
) -> Result<Json<Vec<ResourceView>>, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let views = state.handle.list().await?;
    Ok(Json(views))
}

/// `GET /api/resources/:name`: fetch a single resource view.
pub(crate) async fn get_resource<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Result<Json<ResourceView>, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let view = state.handle.get(&name).await?;
    Ok(Json(view))
}

/// `POST /api/resources/:name/restart`: schedule a restart and return
/// immediately. The actual outcome is observable on `/ws/events`.
///
/// Existence of the resource is verified synchronously so the response
/// can be `404` when the name is unknown, even though the restart
/// itself runs in a detached task.
pub(crate) async fn restart_resource<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    // Surface 404 immediately when the resource is unknown.
    let _ = state.handle.get(&name).await?;

    // Admit the restart synchronously so a duplicate restart already in
    // flight is rejected with `409 Conflict` before any work is scheduled.
    // The permit is moved into the detached task, which holds it for the
    // whole operation and releases it when the restart finishes.
    let permit = state.handle.try_admit(&name, Operation::Restart)?;

    crate::metrics::record_restart();

    let handle = state.handle.clone();
    let resource = name.clone();
    tokio::spawn(async move {
        if let Err(err) = handle.run_with_permit(permit).await {
            tracing::error!(error = %err, resource = %resource, "restart failed");
        }
    });

    Ok(StatusCode::ACCEPTED)
}

/// Query string of `POST /api/resources/:name/start`.
#[derive(Debug, Deserialize)]
pub(crate) struct StartQuery {
    /// Whether the start reaches the stopped dependents of the resource.
    /// Defaults to `true`; `false` starts the resource and the dependencies
    /// it needs, nothing below it.
    #[allow(
        dead_code,
        reason = "read by the start handler once the building phase lands"
    )]
    pub(crate) cascade: Option<bool>,
}

/// `POST /api/resources/:name/start`: schedule a start and return
/// immediately. The actual outcome is observable on `/ws/events`.
///
/// Admitted like a restart: `404` for an unknown name, `409` when the
/// resource, or one the start needs, is held by another operation or is not
/// stopped, then `202` once the detached task owns the permit.
pub(crate) async fn start_resource<H>(
    State(_state): State<ControlState<H>>,
    Path(_name): Path<String>,
    Query(_query): Query<StartQuery>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    unimplemented!("on-demand-resources")
}

/// `POST /api/resources/:name/stop`: schedule a stop of the resource and of
/// every resource that depends on it, and return immediately. The actual
/// outcome is observable on `/ws/events`.
///
/// Admitted like a restart: `404` for an unknown name, `409` when an
/// operation holds the resource or its dependents, or when it is already
/// stopped, then `202` once the detached task owns the permit.
pub(crate) async fn stop_resource<H>(
    State(_state): State<ControlState<H>>,
    Path(_name): Path<String>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    unimplemented!("on-demand-resources")
}
