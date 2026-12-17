//! `${resources.x.port}` renders the number of a `process` port, whichever
//! form declared it (#386).

use lightshuttle_manifest::{PortScheme, ProcessConfig, ProcessPort, ResourceKind};
use lightshuttle_spec::InstanceScope;
use lightshuttle_spec::{ConsumerKind, outputs_for_consumer};

fn process_with(port: ProcessPort) -> ResourceKind {
    let mut config = ProcessConfig::new(vec!["node".to_owned(), "server.js".to_owned()]);
    config.port = Some(port);
    ResourceKind::Process(config)
}

#[test]
fn the_port_reference_renders_the_number_in_every_form() {
    for port in [
        ProcessPort::Number(5000),
        ProcessPort::Detailed {
            port: 5000,
            scheme: PortScheme::Tcp,
        },
        ProcessPort::Detailed {
            port: 5000,
            scheme: PortScheme::Https,
        },
    ] {
        let kind = process_with(port);
        for consumer in [
            ConsumerKind::Container,
            ConsumerKind::Process {
                process_address: "127.0.0.1".parse().expect("valid address literal"),
            },
        ] {
            let outputs =
                outputs_for_consumer(&InstanceScope::primary("shop"), "worker", &kind, consumer)
                    .expect("outputs render");
            assert_eq!(outputs.get("port").map(String::as_str), Some("5000"));
        }
    }
}
