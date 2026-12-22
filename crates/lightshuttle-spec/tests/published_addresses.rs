//! Addresses a started resource is reachable at, and the scheme they are
//! presented under (#386).
//!
//! Resources are lowered from YAML through the public entry point, so each
//! test pins the whole path from a manifest port form to the address shown to
//! the developer, not an isolated helper.

use lightshuttle_spec::InstanceScope;
use std::net::IpAddr;

use lightshuttle_manifest::{Manifest, ResourceKind};
use lightshuttle_spec::{
    ContainerSpec, ImageSource, PortBinding, PortScheme, PublishedAddress, ResourceSpec,
    from_resource, published_addresses,
};

const GATEWAY: &str = "172.18.0.1";

/// Lowers the resource `name` of a manifest, failing the test by assertion
/// when lowering is refused.
fn lowered(yaml: &str, name: &str) -> ResourceSpec {
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let kind: &ResourceKind = manifest.resources.get(name).expect("resource is declared");
    let result = from_resource(&InstanceScope::primary("shop"), name, kind);
    assert!(
        result.is_ok(),
        "resource `{name}` must lower, got: {:?}",
        result.as_ref().err()
    );
    result.expect("checked above").spec
}

fn container_with_ports(ports: &str) -> String {
    format!(
        "project:\n  name: shop\nresources:\n  web:\n    container:\n      image: alpine:3.20\n      ports: {ports}\n"
    )
}

fn process_with_port(port: &str) -> String {
    format!(
        "project:\n  name: shop\nresources:\n  worker:\n    process:\n      command: ['node', 'server.js']\n      port: {port}\n"
    )
}

fn address(host: &str, port: u16, url: Option<&str>) -> PublishedAddress {
    PublishedAddress {
        host: host.to_owned(),
        port,
        url: url.map(str::to_owned),
    }
}

fn addresses_of(spec: &ResourceSpec) -> Vec<PublishedAddress> {
    published_addresses(spec, None)
}

fn bind(address: &str) -> IpAddr {
    address.parse().expect("valid address literal")
}

fn container_spec_publishing_on(host_address: Option<&str>) -> ResourceSpec {
    let mut spec = ContainerSpec::new(
        "shop_web".to_owned(),
        InstanceScope::primary("shop"),
        "web".to_owned(),
        ImageSource::Pull("alpine:3.20".to_owned()),
    );
    spec.ports = vec![PortBinding::new(
        80,
        host_address.map(str::to_owned),
        8080,
        PortScheme::Http,
    )];
    spec.into()
}

// ---- Criterion 2: each form of port mapping ---------------------------------

#[test]
fn integer_form_yields_a_localhost_link() {
    let spec = lowered(&container_with_ports("[8080]"), "web");
    assert_eq!(
        addresses_of(&spec),
        vec![address("localhost", 8080, Some("http://localhost:8080/"))]
    );
}

#[test]
fn host_container_form_publishes_the_host_port_not_the_container_port() {
    let spec = lowered(&container_with_ports("['9090:80']"), "web");
    assert_eq!(
        addresses_of(&spec),
        vec![address("localhost", 9090, Some("http://localhost:9090/"))]
    );
}

#[test]
fn bind_host_container_form_keeps_an_explicit_address() {
    let spec = lowered(&container_with_ports("['192.168.1.10:9090:80']"), "web");
    assert_eq!(
        addresses_of(&spec),
        vec![address(
            "192.168.1.10",
            9090,
            Some("http://192.168.1.10:9090/")
        )]
    );
}

#[test]
fn ipv6_form_is_lowered_and_rendered_between_brackets() {
    let spec = lowered(&container_with_ports("['[::1]:8080:80']"), "web");
    assert_eq!(
        addresses_of(&spec),
        vec![address("[::1]", 8080, Some("http://[::1]:8080/"))]
    );
}

#[test]
fn every_published_port_yields_one_address_in_declaration_order() {
    let spec = lowered(
        &container_with_ports("[8080, '9090:90', '3000:3001']"),
        "web",
    );
    let ports: Vec<u16> = addresses_of(&spec)
        .iter()
        .map(|published| published.port)
        .collect();
    assert_eq!(ports, vec![8080, 9090, 3000]);
}

// ---- Host rule ----------------------------------------------------------------

#[test]
fn absent_empty_wildcard_and_loopback_hosts_all_render_localhost() {
    for host_address in [
        None,
        Some(""),
        Some("0.0.0.0"),
        Some("::"),
        Some("127.0.0.1"),
    ] {
        let spec = container_spec_publishing_on(host_address);
        let hosts: Vec<String> = addresses_of(&spec)
            .into_iter()
            .map(|published| published.host)
            .collect();
        assert_eq!(
            hosts,
            vec!["localhost".to_owned()],
            "host address {host_address:?} must render `localhost`"
        );
    }
}

#[test]
fn an_explicit_ipv4_address_is_kept_as_written() {
    let spec = container_spec_publishing_on(Some("10.1.2.3"));
    let published = addresses_of(&spec);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].host, "10.1.2.3");
}

#[test]
fn a_bare_ipv6_address_is_wrapped_in_brackets() {
    let spec = container_spec_publishing_on(Some("::1"));
    assert_eq!(
        addresses_of(&spec),
        vec![address("[::1]", 8080, Some("http://[::1]:8080/"))]
    );
}

#[test]
fn a_container_ignores_the_process_bind_address() {
    let spec = lowered(&container_with_ports("['8080:80']"), "web");
    assert_eq!(
        published_addresses(&spec, Some(bind(GATEWAY))),
        vec![address("localhost", 8080, Some("http://localhost:8080/"))]
    );
}

// ---- Criteria 1 and 6: no port, process --------------------------------------

#[test]
fn a_container_publishing_nothing_has_no_address() {
    let yaml =
        "project:\n  name: shop\nresources:\n  web:\n    container:\n      image: alpine:3.20\n";
    let spec = lowered(yaml, "web");
    assert!(addresses_of(&spec).is_empty());
    assert!(published_addresses(&spec, Some(bind(GATEWAY))).is_empty());
}

#[test]
fn a_process_without_a_port_has_no_address() {
    let yaml = "project:\n  name: shop\nresources:\n  worker:\n    process:\n      command: ['node', 'server.js']\n";
    let spec = lowered(yaml, "worker");
    assert!(published_addresses(&spec, Some(bind("127.0.0.1"))).is_empty());
    assert!(published_addresses(&spec, Some(bind(GATEWAY))).is_empty());
}

#[test]
fn a_process_bound_to_loopback_renders_localhost() {
    let spec = lowered(&process_with_port("3000"), "worker");
    assert_eq!(
        published_addresses(&spec, Some(bind("127.0.0.1"))),
        vec![address("localhost", 3000, Some("http://localhost:3000/"))]
    );
}

#[test]
fn a_process_bound_to_the_project_gateway_renders_the_gateway() {
    let spec = lowered(&process_with_port("3000"), "worker");
    assert_eq!(
        published_addresses(&spec, Some(bind(GATEWAY))),
        vec![address(GATEWAY, 3000, Some("http://172.18.0.1:3000/"))]
    );
}

#[test]
fn a_process_with_no_bind_address_renders_localhost() {
    let spec = lowered(&process_with_port("3000"), "worker");
    assert_eq!(
        published_addresses(&spec, None),
        vec![address("localhost", 3000, Some("http://localhost:3000/"))]
    );
}

// ---- Criteria 3 and 9, spec side: scheme -------------------------------------

#[test]
fn https_is_derived_from_container_ports_443_and_8443_only() {
    for (mapping, expected_url) in [
        ("'8443:443'", "https://localhost:8443/"),
        ("'9000:8443'", "https://localhost:9000/"),
        ("443", "https://localhost:443/"),
        ("'8080:80'", "http://localhost:8080/"),
        ("'8080:8000'", "http://localhost:8080/"),
    ] {
        let spec = lowered(&container_with_ports(&format!("[{mapping}]")), "web");
        let published = addresses_of(&spec);
        assert_eq!(published.len(), 1, "mapping {mapping}");
        assert_eq!(
            published[0].url.as_deref(),
            Some(expected_url),
            "mapping {mapping}"
        );
    }
}

#[test]
fn the_resolved_binding_carries_the_derived_scheme() {
    let spec = lowered(&container_with_ports("['8443:443', '8080:80']"), "web");
    let container = spec.as_container().expect("a container");
    let schemes: Vec<PortScheme> = container.ports.iter().map(|port| port.scheme).collect();
    assert_eq!(schemes, vec![PortScheme::Https, PortScheme::Http]);
}

#[test]
fn a_process_port_443_resolves_to_https() {
    let spec = lowered(&process_with_port("443"), "worker");
    assert_eq!(
        spec.as_process().expect("a process").port_scheme,
        PortScheme::Https
    );
    assert_eq!(
        published_addresses(&spec, Some(bind("127.0.0.1"))),
        vec![address("localhost", 443, Some("https://localhost:443/"))]
    );
}

#[test]
fn a_declared_scheme_wins_over_the_derived_one() {
    let yaml = container_with_ports(
        "[{ mapping: '8443:443', scheme: http }, { mapping: '8080:80', scheme: https }]",
    );
    let spec = lowered(&yaml, "web");
    let urls: Vec<Option<String>> = addresses_of(&spec)
        .into_iter()
        .map(|published| published.url)
        .collect();
    assert_eq!(
        urls,
        vec![
            Some("http://localhost:8443/".to_owned()),
            Some("https://localhost:8080/".to_owned())
        ]
    );
}

#[test]
fn the_tcp_scheme_removes_the_link_but_keeps_the_address() {
    let yaml = container_with_ports("[{ mapping: '9000:9000', scheme: tcp }]");
    let spec = lowered(&yaml, "web");
    assert_eq!(addresses_of(&spec), vec![address("localhost", 9000, None)]);
}

#[test]
fn the_object_form_accepts_an_integer_mapping() {
    let yaml = container_with_ports("[{ mapping: 7000, scheme: tcp }]");
    let spec = lowered(&yaml, "web");
    assert_eq!(addresses_of(&spec), vec![address("localhost", 7000, None)]);
}

#[test]
fn a_process_object_port_with_tcp_has_no_link() {
    let spec = lowered(&process_with_port("{ port: 5000, scheme: tcp }"), "worker");
    assert_eq!(
        published_addresses(&spec, Some(bind(GATEWAY))),
        vec![address(GATEWAY, 5000, None)]
    );
}

#[test]
fn postgres_and_redis_never_get_a_link() {
    let yaml = "project:\n  name: shop\nresources:\n  db:\n    postgres:\n      version: '16'\n  other:\n    postgres:\n      version: '16'\n      port: 443\n  cache:\n    redis:\n      port: 6380\n";
    assert_eq!(
        addresses_of(&lowered(yaml, "db")),
        vec![address("localhost", 5432, None)]
    );
    assert_eq!(
        addresses_of(&lowered(yaml, "other")),
        vec![address("localhost", 443, None)]
    );
    assert_eq!(
        addresses_of(&lowered(yaml, "cache")),
        vec![address("localhost", 6380, None)]
    );
}

#[test]
fn managed_resources_resolve_to_the_tcp_scheme() {
    let yaml = "project:\n  name: shop\nresources:\n  db:\n    postgres:\n      version: '16'\n  cache:\n    redis:\n      version: '7'\n";
    for name in ["db", "cache"] {
        let spec = lowered(yaml, name);
        let container = spec.as_container().expect("a container");
        assert_eq!(container.ports[0].scheme, PortScheme::Tcp, "{name}");
    }
}
