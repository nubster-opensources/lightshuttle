//! Single decision on how containers of a project reach the host.
//!
//! The address a native process listens on and the `extra_hosts` alias given
//! to every container derive from the same value, so they cannot diverge.

use std::net::{IpAddr, Ipv4Addr};

use lightshuttle_spec::HOST_GATEWAY_NAME;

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

/// Address a native process binds to when no container needs to reach it, and
/// the only one a Docker Desktop daemon makes reachable from a container.
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Alias target understood by the daemon: the engine resolves it itself.
const ENGINE_HOST_GATEWAY: &str = "host-gateway";

impl HostReachability {
    /// Decides from what the daemon reports.
    ///
    /// Docker Desktop proxies the host loopback into every container and its
    /// project gateway is not an address the host can bind to, so it keeps the
    /// loopback. A bare engine resolves `host-gateway` to the default bridge
    /// gateway, not to the project network one, so the alias must name the
    /// project gateway explicitly.
    ///
    /// # Errors
    ///
    /// Returns [`MissingGateway`] when a bare engine has a project network
    /// that carries no IPv4 gateway.
    pub(crate) fn decide(
        is_docker_desktop: bool,
        project_gateway: Option<IpAddr>,
        has_project_network: bool,
    ) -> Result<Self, MissingGateway> {
        if !has_project_network {
            return Ok(Self::LoopbackOnly);
        }
        if is_docker_desktop {
            return Ok(Self::DesktopProxy);
        }
        project_gateway
            .map(Self::ProjectGateway)
            .ok_or(MissingGateway)
    }

    /// Address a native process binds to.
    pub(crate) fn process_bind_address(self) -> IpAddr {
        match self {
            Self::LoopbackOnly | Self::DesktopProxy => LOOPBACK,
            Self::ProjectGateway(gateway) => gateway,
        }
    }

    /// Alias for a container that must start whatever the network reports.
    ///
    /// A container never depends on the project gateway to start: when a bare
    /// engine reports a network without an IPv4 gateway, the container keeps
    /// the engine `host-gateway` alias, exactly as before the gateway was
    /// read. Only a native process, which has to bind somewhere, treats the
    /// missing gateway as an error.
    pub(crate) fn container_host_alias_or_default(
        decision: Result<Self, MissingGateway>,
    ) -> String {
        decision
            .unwrap_or(Self::LoopbackOnly)
            .container_host_alias()
    }

    /// `extra_hosts` entry given to every container of the project.
    pub(crate) fn container_host_alias(self) -> String {
        let target = match self {
            Self::LoopbackOnly | Self::DesktopProxy => ENGINE_HOST_GATEWAY.to_owned(),
            Self::ProjectGateway(gateway) => gateway.to_string(),
        };
        format!("{HOST_GATEWAY_NAME}:{target}")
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

    #[test]
    fn a_container_falls_back_to_the_engine_alias_when_the_gateway_is_missing() {
        let decision = HostReachability::decide(false, None, true);
        assert_eq!(
            HostReachability::container_host_alias_or_default(decision),
            "host.docker.internal:host-gateway"
        );
    }

    #[test]
    fn a_container_keeps_the_project_gateway_alias_when_it_is_known() {
        let decision = HostReachability::decide(false, Some(gateway(172, 18, 0, 1)), true);
        assert_eq!(
            HostReachability::container_host_alias_or_default(decision),
            "host.docker.internal:172.18.0.1"
        );
    }
}
