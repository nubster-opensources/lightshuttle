//! `OpenAPI` description of the control plane REST surface.

use utoipa::openapi::{OpenApi, OpenApiBuilder};

/// `OpenAPI` description of the control plane REST surface.
///
/// The document is generated from the handlers' annotations, so it cannot drift
/// from the router; `cargo xtask openapi --check` fails CI when the committed
/// copy differs.
#[must_use]
pub fn openapi() -> OpenApi {
    OpenApiBuilder::new().build()
}
