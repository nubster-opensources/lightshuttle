//! Addresses at which a started resource is reachable from the developer's
//! machine.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::resource_spec::ResourceSpec;

/// One host address at which a resource is reachable from the developer's
/// machine.
///
/// Derived from the published host ports of a lowered resource, one address
/// per port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedAddress {
    /// Host to connect to: `localhost`, an explicit address (IPv6 between
    /// brackets), or the gateway a `process` listens on.
    pub host: String,
    /// Port published on that host.
    pub port: u16,
    /// Link to open, `Some("http://host:port/")` for an `http` or `https`
    /// scheme, `None` for `tcp`, where only `host:port` makes sense.
    pub url: Option<String>,
}

/// Derives the addresses of one lowered resource, one per published host
/// port.
///
/// `bind_address` is the address a `process` was told to listen on; it is
/// ignored for a container, which publishes through the container daemon.
/// A resource that publishes no port yields no address.
///
/// Host rule: an absent, empty, `0.0.0.0`, `::` or `127.0.0.1` address
/// renders as `localhost`; any other address is kept as written, IPv6
/// between brackets.
#[must_use]
pub fn published_addresses(
    spec: &ResourceSpec,
    bind_address: Option<IpAddr>,
) -> Vec<PublishedAddress> {
    let _ = (spec, bind_address);
    Vec::new()
}
