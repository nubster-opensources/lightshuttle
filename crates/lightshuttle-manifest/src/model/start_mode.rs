//! When a resource is started by `lightshuttle up`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// When a resource is started by `lightshuttle up`.
///
/// Corresponds to the `start:` key of a `container`, `dockerfile` or
/// `process` resource. The default is [`StartMode::Automatic`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum StartMode {
    /// Started by `up`, in dependency order. The default.
    #[default]
    Automatic,
    /// Registered by `up` but left stopped until started on request.
    Manual,
}

impl StartMode {
    /// Whether `up` starts the resource by itself.
    ///
    /// Used as the `skip_serializing_if` predicate so the default is never
    /// written back to a manifest.
    #[must_use]
    pub fn is_automatic(&self) -> bool {
        matches!(self, Self::Automatic)
    }
}
