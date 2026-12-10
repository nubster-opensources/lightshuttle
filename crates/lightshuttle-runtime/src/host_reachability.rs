//! Single decision on how containers of a project reach the host.
//!
//! The address a native process listens on and the `extra_hosts` alias given
//! to every container derive from the same value, so they cannot diverge.

use std::net::{IpAddr, Ipv4Addr};

/// How containers of a project reach the host, and where a native process
/// must listen to be reachable from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostReachability {
    /// No container needs the host: the process listens on the loopback.
    /// Containers keep the `host-gateway` alias.
    LoopbackOnly,
    /// Docker Desktop proxies the host loopback into containers.
    DesktopProxy,
    /// Bare engine: the process listens on the project network gateway and
    /// containers resolve the alias to that same address.
    ProjectGateway(IpAddr),
}

/// A bare engine reported a project network without an IPv4 gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MissingGateway;

impl HostReachability {
    /// Decides from what the daemon reports.
    ///
    /// # Errors
    ///
    /// Returns [`MissingGateway`] when a bare engine has a project network
    /// that carries no IPv4 gateway.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn decide(
        _is_docker_desktop: bool,
        _project_gateway: Option<IpAddr>,
        _has_project_network: bool,
    ) -> Result<Self, MissingGateway> {
        Ok(Self::LoopbackOnly)
    }

    /// Address a native process binds to.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn process_bind_address(self) -> IpAddr {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    }

    /// `extra_hosts` entry given to every container of the project.
    pub(crate) fn container_host_alias(self) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{HostReachability, MissingGateway};
    use std::net::{IpAddr, Ipv4Addr};

    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    fn gateway(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    #[test]
    fn a_bare_engine_aliases_the_project_gateway() {
        let reachability = HostReachability::decide(false, Some(gateway(172, 18, 0, 1)), true)
            .expect("a bare engine with a gateway is decidable");
        assert_eq!(
            reachability.container_host_alias(),
            "host.docker.internal:172.18.0.1"
        );
        assert_eq!(reachability.process_bind_address(), gateway(172, 18, 0, 1));
    }

    #[test]
    fn docker_desktop_keeps_the_host_gateway_alias() {
        let reachability = HostReachability::decide(true, Some(gateway(172, 18, 0, 1)), true)
            .expect("Docker Desktop is always decidable");
        assert_eq!(
            reachability.container_host_alias(),
            "host.docker.internal:host-gateway"
        );
        assert_eq!(reachability.process_bind_address(), LOOPBACK);
    }

    #[test]
    fn no_project_network_binds_the_loopback() {
        let reachability =
            HostReachability::decide(false, None, false).expect("no network is decidable");
        assert_eq!(reachability.process_bind_address(), LOOPBACK);
        assert_eq!(
            reachability.container_host_alias(),
            "host.docker.internal:host-gateway"
        );
    }

    #[test]
    fn the_alias_and_the_bind_address_never_diverge_on_a_bare_engine() {
        for candidate in [
            gateway(172, 18, 0, 1),
            gateway(172, 19, 0, 1),
            gateway(192, 168, 240, 1),
            gateway(10, 5, 0, 1),
        ] {
            let reachability = HostReachability::decide(false, Some(candidate), true)
                .expect("a bare engine with a gateway is decidable");
            assert_eq!(
                reachability.container_host_alias(),
                format!(
                    "host.docker.internal:{}",
                    reachability.process_bind_address()
                )
            );
            assert_eq!(reachability.process_bind_address(), candidate);
        }
    }

    #[test]
    fn a_bare_engine_without_gateway_is_an_error() {
        assert_eq!(
            HostReachability::decide(false, None, true),
            Err(MissingGateway)
        );
    }
}
