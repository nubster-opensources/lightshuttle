//! Port mapping representation.
//!
//! [`PortMapping`] appears in the `ports` field of [`crate::ContainerConfig`] and
//! [`crate::DockerfileConfig`]. Three forms are accepted: a bare integer for the
//! short form, a full `"host:container"` string, or an object that adds a
//! [`PortScheme`] to either of them.

use std::fmt;

use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::port_scheme::{PortScheme, deserialize_scheme_field};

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
#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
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
    #[serde(deserialize_with = "deserialize_scheme_field")]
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

/// Visitor dispatching on the type of the value, so that an error inside the
/// object form keeps its own message and path instead of collapsing into the
/// generic "did not match any variant" of an untagged enum.
struct PortMappingVisitor;

impl<'de> Visitor<'de> for PortMappingVisitor {
    type Value = PortMapping;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "a port number, a `host:container` string, or an object `{ mapping, scheme }`",
        )
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        u16::try_from(value)
            .map(PortMapping::Container)
            .map_err(|_| E::custom(format!("port `{value}` is out of range")))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        u16::try_from(value)
            .map(PortMapping::Container)
            .map_err(|_| E::custom(format!("port `{value}` is out of range")))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(PortMapping::Mapping(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(PortMapping::Mapping(value))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        DetailedPortMapping::deserialize(MapAccessDeserializer::new(map)).map(PortMapping::Detailed)
    }
}

impl<'de> Deserialize<'de> for PortMapping {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PortMappingVisitor)
    }
}
