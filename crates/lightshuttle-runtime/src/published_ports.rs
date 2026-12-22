//! Reading the ports a container published back from what the daemon reports.

use std::collections::HashMap;

use bollard::models::PortBinding as BollardPortBinding;

use crate::runtime::PublishedPort;

/// Host interface the runtime binds published ports to.
const LOOPBACK_HOST_IP: &str = "127.0.0.1";

/// The TCP ports of an inspected container, as bound on the host loopback.
///
/// `ports` is the `NetworkSettings.Ports` map of the inspection, keyed by
/// `<container port>/<protocol>`. Only TCP entries bound on `127.0.0.1` are
/// kept: that is the one interface the runtime publishes on, and the address a
/// native process is given. A key with no binding, a binding without a number
/// and a zero port name nothing reachable, so they are left out: the caller
/// turns an absent port into an error naming it. The result is ordered by
/// container port so that it never depends on map iteration order.
pub(crate) fn published_tcp_ports(
    ports: &HashMap<String, Option<Vec<BollardPortBinding>>>,
) -> Vec<PublishedPort> {
    let mut published: Vec<PublishedPort> = ports
        .iter()
        .filter_map(|(key, bindings)| {
            let container_port = key.strip_suffix("/tcp")?.parse::<u16>().ok()?;
            let host_port = bindings
                .as_ref()?
                .iter()
                .find(|binding| binding.host_ip.as_deref() == Some(LOOPBACK_HOST_IP))
                .and_then(|binding| binding.host_port.as_deref())
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|port| *port != 0)?;
            Some(PublishedPort {
                container_port,
                host_port,
            })
        })
        .collect();
    published.sort_by_key(|port| port.container_port);
    published
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(host_ip: &str, host_port: &str) -> BollardPortBinding {
        BollardPortBinding {
            host_ip: Some(host_ip.to_owned()),
            host_port: Some(host_port.to_owned()),
        }
    }

    #[test]
    fn reads_the_loopback_binding_of_a_tcp_port() {
        let ports = HashMap::from([(
            "5432/tcp".to_owned(),
            Some(vec![binding("127.0.0.1", "49153")]),
        )]);

        assert_eq!(
            published_tcp_ports(&ports),
            vec![PublishedPort {
                container_port: 5432,
                host_port: 49153
            }]
        );
    }

    #[test]
    fn ignores_udp_unbound_and_other_interface_entries() {
        let ports = HashMap::from([
            (
                "53/udp".to_owned(),
                Some(vec![binding("127.0.0.1", "5353")]),
            ),
            ("6379/tcp".to_owned(), None),
            (
                "8080/tcp".to_owned(),
                Some(vec![binding("0.0.0.0", "50000")]),
            ),
            ("9000/tcp".to_owned(), Some(vec![binding("127.0.0.1", "0")])),
        ]);

        assert!(published_tcp_ports(&ports).is_empty());
    }

    #[test]
    fn orders_by_container_port() {
        let ports = HashMap::from([
            (
                "90/tcp".to_owned(),
                Some(vec![binding("127.0.0.1", "50002")]),
            ),
            (
                "80/tcp".to_owned(),
                Some(vec![binding("127.0.0.1", "50001")]),
            ),
        ]);

        let found: Vec<u16> = published_tcp_ports(&ports)
            .iter()
            .map(|port| port.container_port)
            .collect();
        assert_eq!(found, vec![80, 90]);
    }
}
