//! The object form of `ports` entries and of `process.port` (#386).
//!
//! Reading and round-tripping are shape; the diagnostics for an unknown
//! scheme are behaviour, and are what these tests mostly pin.

use lightshuttle_manifest::{
    DetailedPortMapping, Manifest, PortMapping, PortScheme, PortTarget, ProcessPort, ResourceKind,
};

const OBJECT_FORMS: &str = r"
project:
  name: shop
resources:
  web:
    container:
      image: alpine:3.20
      ports:
        - 8080
        - '9090:90'
        - { mapping: '9000:9000', scheme: tcp }
        - { mapping: 7000, scheme: https }
  worker:
    process:
      command: ['node', 'server.js']
      port: { port: 5000, scheme: tcp }
";

fn error_text(error: &lightshuttle_manifest::ManifestError) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(" | ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[test]
fn the_object_form_of_a_port_mapping_is_read() {
    let manifest = Manifest::parse(OBJECT_FORMS).expect("object forms parse");
    let Some(ResourceKind::Container(config)) = manifest.resources.get("web") else {
        panic!("`web` must be a container");
    };
    assert_eq!(
        config.ports,
        vec![
            PortMapping::Container(8080),
            PortMapping::Mapping("9090:90".to_owned()),
            PortMapping::Detailed(DetailedPortMapping {
                mapping: PortTarget::Mapping("9000:9000".to_owned()),
                scheme: PortScheme::Tcp,
            }),
            PortMapping::Detailed(DetailedPortMapping {
                mapping: PortTarget::Container(7000),
                scheme: PortScheme::Https,
            }),
        ]
    );
}

#[test]
fn the_object_form_of_process_port_is_read() {
    let manifest = Manifest::parse(OBJECT_FORMS).expect("object forms parse");
    let Some(ResourceKind::Process(config)) = manifest.resources.get("worker") else {
        panic!("`worker` must be a process");
    };
    assert_eq!(
        config.port,
        Some(ProcessPort::Detailed {
            port: 5000,
            scheme: PortScheme::Tcp
        })
    );
    assert_eq!(config.port.as_ref().map(ProcessPort::number), Some(5000));
}

#[test]
fn the_object_forms_survive_a_yaml_round_trip() {
    let original = Manifest::parse(OBJECT_FORMS).expect("object forms parse");
    let yaml = original.to_yaml().expect("to_yaml succeeds");
    let reparsed = Manifest::parse(&yaml).expect("re-parse succeeds");
    assert_eq!(original, reparsed);
}

#[test]
fn an_unknown_port_scheme_is_refused_naming_the_resource() {
    let yaml = r"
project:
  name: shop
resources:
  storefront:
    container:
      image: alpine:3.20
      ports:
        - { mapping: 8080, scheme: gopher }
";
    let error = Manifest::parse(yaml).expect_err("an unknown scheme must be refused");
    let text = error_text(&error);
    assert!(
        text.contains("storefront") && text.contains("scheme"),
        "the diagnostic must name the resource and the field, got: {text}"
    );
}

#[test]
fn an_unknown_process_port_scheme_is_refused_naming_the_resource() {
    let yaml = r"
project:
  name: shop
resources:
  backend:
    process:
      command: ['node', 'server.js']
      port: { port: 5000, scheme: gopher }
";
    let error = Manifest::parse(yaml).expect_err("an unknown scheme must be refused");
    let text = error_text(&error);
    assert!(
        text.contains("backend") && text.contains("scheme"),
        "the diagnostic must name the resource and the field, got: {text}"
    );
}
