//! Addresses at which a started resource is reachable from the developer's
//! machine.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};

use lightshuttle_manifest::PortScheme;

use crate::resource_spec::ResourceSpec;

/// Host shown for any address that means "this machine".
const LOCALHOST: &str = "localhost";

/// One host address at which a resource is reachable from the developer's
/// machine.
///
/// Derived from the published host ports of a lowered resource, one address
/// per port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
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
    match spec {
        ResourceSpec::Container(container) => container
            .ports
            .iter()
            .map(|binding| {
                address(
                    host_of_text(binding.host_address.as_deref()),
                    binding.host_port,
                    binding.scheme,
                )
            })
            .collect(),
        ResourceSpec::Process(process) => process
            .port
            .map(|port| address(host_of_ip(bind_address), port, process.port_scheme))
            .into_iter()
            .collect(),
    }
}

/// A host ready to be shown, and whether it is safe to put in a link.
struct Host {
    text: String,
    is_linkable: bool,
}

fn localhost() -> Host {
    Host {
        text: LOCALHOST.to_owned(),
        is_linkable: true,
    }
}

fn host_of_ip(address: Option<IpAddr>) -> Host {
    match address {
        None => localhost(),
        Some(ip) if ip.is_unspecified() => localhost(),
        Some(IpAddr::V4(ip)) if ip == Ipv4Addr::LOCALHOST => localhost(),
        Some(IpAddr::V4(ip)) => Host {
            text: ip.to_string(),
            is_linkable: true,
        },
        Some(IpAddr::V6(ip)) => Host {
            text: format!("[{ip}]"),
            is_linkable: true,
        },
    }
}

/// Reads a host written as text in a port binding.
///
/// Only a parsed address is ever linkable. Anything else is shown as written,
/// without a link, so that no raw manifest text reaches a link.
fn host_of_text(text: Option<&str>) -> Host {
    match text {
        None | Some("") => localhost(),
        Some(text) => match text.parse::<IpAddr>() {
            Ok(ip) => host_of_ip(Some(ip)),
            Err(_) => Host {
                text: text.to_owned(),
                is_linkable: false,
            },
        },
    }
}

fn address(host: Host, port: u16, scheme: PortScheme) -> PublishedAddress {
    let url = match scheme {
        PortScheme::Http if host.is_linkable => Some(format!("http://{}:{port}/", host.text)),
        PortScheme::Https if host.is_linkable => Some(format!("https://{}:{port}/", host.text)),
        _ => None,
    };
    PublishedAddress {
        host: host.text,
        port,
        url,
    }
}
