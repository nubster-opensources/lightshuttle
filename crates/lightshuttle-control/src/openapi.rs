//! `OpenAPI` description of the control plane REST surface.

use lightshuttle_runtime::{ResourceStatus, ResourceView};
use utoipa::OpenApi;

use crate::error::ApiErrorBody;
use crate::routes::{events_ws, healthz, logs_ws, metrics, resources};

/// Source of the generated document: the annotated handlers and the wire
/// schemas they reference.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "lightshuttle control plane",
        description = "Local REST surface of the LightShuttle control plane. It has no \
                       authentication and is meant for loopback use only.",
        version = env!("CARGO_PKG_VERSION"),
    ),
    paths(
        healthz::healthz,
        metrics::metrics,
        resources::list_resources,
        resources::get_resource,
        resources::restart_resource,
        resources::start_resource,
        resources::stop_resource,
        logs_ws::logs_ws,
        events_ws::events_ws,
    ),
    components(schemas(ApiErrorBody, ResourceView, ResourceStatus)),
)]
struct ControlPlaneApi;

/// `OpenAPI` description of the control plane REST surface.
///
/// The document is generated from the handlers' annotations, so it cannot drift
/// from the router; `cargo xtask openapi --check` fails CI when the committed
/// copy differs.
#[must_use]
pub fn openapi() -> utoipa::openapi::OpenApi {
    ControlPlaneApi::openapi()
}
