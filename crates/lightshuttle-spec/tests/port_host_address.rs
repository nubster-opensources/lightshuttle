//! The host address of a `ports` entry must be an IP address (#386).
//!
//! An empty address used to reach the container daemon as an empty host IP,
//! which publishes the port on every interface instead of the loopback
//! default. A name used to reach the daemon too, which refused it only at
//! start. Both are now refused when the resource is lowered.

use lightshuttle_manifest::{Manifest, ResourceKind};
use lightshuttle_spec::InstanceScope;
use lightshuttle_spec::{ResourceSpec, SpecError, from_resource};

fn lower_ports(ports: &str) -> Result<ResourceSpec, SpecError> {
    let yaml = format!(
        "project:\n  name: shop\nresources:\n  web:\n    container:\n      image: alpine:3.20\n      ports: {ports}\n"
    );
    let manifest = Manifest::parse(&yaml).expect("manifest parses");
    let kind: &ResourceKind = manifest.resources.get("web").expect("resource is declared");
    from_resource(&InstanceScope::primary("shop"), "web", kind).map(|resolved| resolved.spec)
}

fn host_addresses(spec: &ResourceSpec) -> Vec<Option<String>> {
    match spec {
        ResourceSpec::Container(container) => container
            .ports
            .iter()
            .map(|binding| binding.host_address.clone())
            .collect(),
        other @ ResourceSpec::Process(_) => panic!("expected a container, got: {other:?}"),
    }
}

#[test]
fn an_empty_host_address_is_refused_instead_of_publishing_on_every_interface() {
    let error = lower_ports("[':8080:80']").expect_err("an empty host address must be refused");
    assert!(
        error.to_string().contains("invalid host address"),
        "the diagnostic must name the host address, got: {error}"
    );
}

#[test]
fn a_host_name_is_refused_as_a_host_address() {
    let error = lower_ports("['localhost:8080:80']").expect_err("a host name must be refused");
    assert!(
        error
            .to_string()
            .contains("invalid host address `localhost`"),
        "the diagnostic must quote the address, got: {error}"
    );
}

#[test]
fn ip_host_addresses_are_kept_as_written() {
    let spec = lower_ports("['0.0.0.0:8080:80', '192.168.1.10:9090:90', '[::1]:7070:70']")
        .expect("IP host addresses lower");
    assert_eq!(
        host_addresses(&spec),
        vec![
            Some("0.0.0.0".to_owned()),
            Some("192.168.1.10".to_owned()),
            Some("::1".to_owned()),
        ]
    );
}
