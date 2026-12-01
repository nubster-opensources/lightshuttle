//! Scheme under which a published port is presented to the developer.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How the service behind a published port is addressed.
///
/// The scheme decides whether the dashboard renders the address as a link
/// (`http`, `https`) or as a plain `host:port` to copy (`tcp`). It never
/// changes what is published: container exports ignore it.
///
/// When a manifest does not declare it, the scheme is derived from the port:
/// `https` on 443 and 8443, `http` otherwise. `postgres` and `redis` always
/// resolve to `tcp`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PortScheme {
    /// Plain HTTP: rendered as an `http://` link.
    Http,
    /// HTTP over TLS: rendered as an `https://` link.
    Https,
    /// Any other protocol: rendered as a `host:port` to copy, without a link.
    Tcp,
}
