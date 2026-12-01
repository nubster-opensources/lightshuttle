//! Port mapping representation.
//!
//! [`PortMapping`] appears in the `ports` field of [`crate::ContainerConfig`] and
//! [`crate::DockerfileConfig`]. Three forms are accepted: a bare integer for the
//! short form, a full `"host:container"` string, or an object that adds a
//! [`PortScheme`] to either of them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::port_scheme::PortScheme;

/// Port mapping for a container resource.
///
/// Three forms are accepted in the manifest:
///
/// - Integer short form: the runtime mirrors the container port on an
///   identical host port. Example: `8080` maps `0.0.0.0:8080 -> 8080`.
/// - String full form: supports the `"host:container"` and
///   `"bind_addr:host:container"` syntaxes understood by the container
///   runtime. Example: `"127.0.0.1:9090:9090"`.
/// - Object form: `{ mapping: "9000:9000", scheme: tcp }`, the same mapping
///   as the other two plus the scheme the address is presented under.
///
/// Used in the `ports` field of [`crate::ContainerConfig`] and
/// [`crate::DockerfileConfig`].
#[non_exhaustive]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum PortMapping {
    /// Short form: just the container port number. The runtime mirrors it
    /// on the same host port.
    Container(u16),

    /// Full form: `"host:container"` or `"bind_addr:host:container"`.
    Mapping(String),

    /// Object form: a mapping together with its scheme.
    Detailed(DetailedPortMapping),
}

/// Object form of a [`PortMapping`]: a mapping and the scheme of its address.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DetailedPortMapping {
    /// The mapping itself, in either the integer or the string form.
    pub mapping: PortTarget,

    /// Scheme under which the published address is presented.
    pub scheme: PortScheme,
}

/// The mapping carried by a [`DetailedPortMapping`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum PortTarget {
    /// Short form: just the container port number.
    Container(u16),

    /// Full form: `"host:container"` or `"bind_addr:host:container"`.
    Mapping(String),
}
