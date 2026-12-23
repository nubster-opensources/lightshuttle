//! `GET /api/resources`, `GET /api/resources/:name`,
//! `POST /api/resources/:name/restart`, `POST /api/resources/:name/start`
//! and `POST /api/resources/:name/stop`.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use lightshuttle_runtime::{
    LifecycleHandle, LifecycleHandleError, Operation, ResourceView, StartScope,
};
use serde::Deserialize;

use crate::error::{ApiError, ApiErrorBody};
use crate::runtime_message::ErrorChain;
use crate::state::ControlState;

/// `GET /api/resources`: list every resource managed by the stack.
#[utoipa::path(
    get,
    path = "/api/resources",
    tag = "resources",
    summary = "List every resource",
    params(),
    responses(
        (status = 200, description = "Every resource managed by the stack", body = Vec<ResourceView>),
        (status = 500, description = "The runtime failed; the body holds a fixed message, the detail goes to the server log", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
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
#[utoipa::path(
    get,
    path = "/api/resources/{name}",
    tag = "resources",
    summary = "Fetch one resource",
    params(("name" = String, Path, description = "Manifest-declared resource name")),
    responses(
        (status = 200, description = "The resource", body = ResourceView),
        (status = 404, description = "No resource has this name", body = ApiErrorBody),
        (status = 500, description = "The runtime failed; the body holds a fixed message, the detail goes to the server log", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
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
#[utoipa::path(
    post,
    path = "/api/resources/{name}/restart",
    tag = "resources",
    summary = "Schedule a restart",
    params(("name" = String, Path, description = "Manifest-declared resource name")),
    responses(
        (status = 202, description = "The restart is scheduled; its outcome is observable on `/ws/events`"),
        (status = 404, description = "No resource has this name", body = ApiErrorBody),
        (status = 409, description = "An operation holds the resource or one it needs, or the status of the resource refuses the operation", body = ApiErrorBody),
        (status = 500, description = "The runtime failed; the body holds a fixed message, the detail goes to the server log", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
pub(crate) async fn restart_resource<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let status = schedule(&state, &name, Operation::Restart, "restart").await?;
    crate::metrics::record_restart();
    Ok(status)
}

/// Query string of `POST /api/resources/:name/start`.
#[derive(Debug, Deserialize)]
pub(crate) struct StartQuery {
    /// Whether the start reaches the stopped dependents of the resource.
    /// Defaults to `true`; `false` starts the resource and the dependencies
    /// it needs, nothing below it.
    pub(crate) cascade: Option<bool>,
}

/// `POST /api/resources/:name/start`: schedule a start and return
/// immediately. The actual outcome is observable on `/ws/events`.
///
/// Admitted like a restart: `404` for an unknown name, `409` when the
/// resource, or one the start needs, is held by another operation or is not
/// stopped, then `202` once the detached task owns the permit.
#[utoipa::path(
    post,
    path = "/api/resources/{name}/start",
    tag = "resources",
    summary = "Schedule a start",
    params(("name" = String, Path, description = "Manifest-declared resource name"),
        ("cascade" = Option<bool>, Query, description = "Whether the start reaches the stopped dependents of the resource; defaults to true")
    ),
    responses(
        (status = 202, description = "The start is scheduled; its outcome is observable on `/ws/events`"),
        (status = 404, description = "No resource has this name", body = ApiErrorBody),
        (status = 409, description = "An operation holds the resource or one it needs, or the status of the resource refuses the operation", body = ApiErrorBody),
        (status = 500, description = "The runtime failed; the body holds a fixed message, the detail goes to the server log", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
pub(crate) async fn start_resource<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
    Query(query): Query<StartQuery>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let scope = if query.cascade.unwrap_or(true) {
        StartScope::WithDependents
    } else {
        StartScope::ResourceOnly
    };
    schedule(&state, &name, Operation::Start(scope), "start").await
}

/// `POST /api/resources/:name/stop`: schedule a stop of the resource and of
/// every resource that depends on it, and return immediately. The actual
/// outcome is observable on `/ws/events`.
///
/// Admitted like a restart: `404` for an unknown name, `409` when an
/// operation holds the resource or its dependents, or when it is already
/// stopped, then `202` once the detached task owns the permit.
#[utoipa::path(
    post,
    path = "/api/resources/{name}/stop",
    tag = "resources",
    summary = "Schedule a stop",
    params(("name" = String, Path, description = "Manifest-declared resource name")),
    responses(
        (status = 202, description = "The stop is scheduled for the resource and its dependents; its outcome is observable on `/ws/events`"),
        (status = 404, description = "No resource has this name", body = ApiErrorBody),
        (status = 409, description = "An operation holds the resource or one it needs, or the status of the resource refuses the operation", body = ApiErrorBody),
        (status = 500, description = "The runtime failed; the body holds a fixed message, the detail goes to the server log", body = ApiErrorBody),
        (status = 401, description = "The access token is missing or invalid", body = ApiErrorBody),
    ),
)]
pub(crate) async fn stop_resource<H>(
    State(state): State<ControlState<H>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    schedule(&state, &name, Operation::Stop, "stop").await
}

/// Admit `operation` on `name` synchronously, then run it in a detached task.
///
/// The existence of the resource is checked first so an unknown name is a
/// `404`. Admission then answers `409 Conflict` for an operation that
/// overlaps one in flight or that the status of the resource refuses, before
/// any work is scheduled. The permit moves into the detached task, which
/// holds it for the whole operation and releases it when the operation ends;
/// a failure there is logged, the caller having been answered already.
async fn schedule<H>(
    state: &ControlState<H>,
    name: &str,
    operation: Operation,
    label: &'static str,
) -> Result<StatusCode, ApiError>
where
    H: LifecycleHandle + Clone + Send + Sync + 'static,
{
    let _ = state.handle.get(name).await?;
    let permit = state.handle.try_admit(name, operation)?;

    let handle = state.handle.clone();
    let resource = name.to_owned();
    tokio::spawn(async move {
        if let Err(err) = handle.run_with_permit(permit).await {
            match &err {
                LifecycleHandleError::Runtime(source) => {
                    tracing::error!(error = %ErrorChain(source), resource = %resource, "{label} failed");
                }
                other => tracing::error!(error = %other, resource = %resource, "{label} failed"),
            }
        }
    });

    Ok(StatusCode::ACCEPTED)
}
