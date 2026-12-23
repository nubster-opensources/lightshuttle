//! `OpenAPI` description of the control plane REST surface.

use lightshuttle_runtime::{ResourceStatus, ResourceView};
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::error::ApiErrorBody;
use crate::routes::{events_ws, healthz, logs_ws, metrics, resources, shutdown};

/// Source of the generated document: the annotated handlers and the wire
/// schemas they reference.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "lightshuttle control plane",
        description = "Local REST surface of the LightShuttle control plane. Every \
                       request carries the access token of the instance. Meant for loopback \
                       use only.",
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
        shutdown::shutdown,
        logs_ws::logs_ws,
        events_ws::events_ws,
    ),
    components(schemas(ApiErrorBody, ResourceView, ResourceStatus)),
    modifiers(&AccessTokenScheme),
    security(("access_token" = [])),
)]
struct ControlPlaneApi;

/// Declares the bearer scheme that the whole document requires. The session
/// cookie of the dashboard is left out: its name depends on the instance.
struct AccessTokenScheme;

impl Modify for AccessTokenScheme {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi
            .components
            .get_or_insert_with(Default::default)
            .add_security_scheme(
                "access_token",
                SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
            );
    }
}

/// `OpenAPI` description of the control plane REST surface.
///
/// The document is generated from the handlers' annotations, so it cannot drift
/// from the router; `cargo xtask openapi --check` fails CI when the committed
/// copy differs.
#[must_use]
pub fn openapi() -> utoipa::openapi::OpenApi {
    ControlPlaneApi::openapi()
}
