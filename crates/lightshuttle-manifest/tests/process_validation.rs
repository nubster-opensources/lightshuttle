//! Validation tests for the `process` resource kind: the three refusals a
//! `process` declaration introduces, plus a control case that must be
//! accepted.

use lightshuttle_manifest::{Manifest, ManifestError};

fn reference_to_portless_process(property: &str) -> String {
    format!(
        r#"
project:
  name: app
resources:
  worker:
    process:
      command: ["node", "server.js"]
  api:
    container:
      image: alpine
      env:
        WORKER_TARGET: "${{resources.worker.{property}}}"
"#
    )
}

#[test]
fn reference_to_host_of_a_portless_process_is_refused() {
    let yaml = reference_to_portless_process("host");
    let err = Manifest::parse(&yaml)
        .expect_err("a `.host` reference to a portless process must be refused");
    let message = err.to_string();
    assert!(
        message.contains("api") && message.contains("worker"),
        "the message must name both the consumer `api` and the referenced resource `worker`, got: {message}"
    );
}

#[test]
fn reference_to_url_of_a_portless_process_is_refused() {
    let yaml = reference_to_portless_process("url");
    let err = Manifest::parse(&yaml)
        .expect_err("a `.url` reference to a portless process must be refused");
    match err {
        ManifestError::ProcessUrlReference { consumer, target } => {
            assert_eq!(consumer, "api");
            assert_eq!(target, "worker");
        }
        other => panic!("expected ProcessUrlReference, got {other:?}"),
    }
}

#[test]
fn reference_to_url_of_a_process_with_a_port_is_refused() {
    let yaml = r#"
project:
  name: app
resources:
  web:
    process:
      command: ["node", "server.js"]
      port: 4000
  api:
    container:
      image: alpine
      env:
        WEB_URL: "${resources.web.url}"
"#;
    let err = Manifest::parse(yaml)
        .expect_err("a `.url` reference to a process with a port must be refused");
    assert!(
        err.to_string().contains("${resources.web.host}"),
        "the message must point at host and port, got: {err}"
    );
    match err {
        ManifestError::ProcessUrlReference { consumer, target } => {
            assert_eq!(consumer, "api");
            assert_eq!(target, "web");
        }
        other => panic!("expected ProcessUrlReference, got {other:?}"),
    }
}

#[test]
fn reference_to_port_of_a_portless_process_is_refused() {
    let yaml = reference_to_portless_process("port");
    let err = Manifest::parse(&yaml)
        .expect_err("a `.port` reference to a portless process must be refused");
    let message = err.to_string();
    assert!(
        message.contains("api") && message.contains("worker"),
        "the message must name both the consumer `api` and the referenced resource `worker`, got: {message}"
    );
}

#[test]
fn process_depending_on_a_portless_container_is_refused() {
    let yaml = r"
project:
  name: app
resources:
  db:
    container:
      image: alpine
  worker:
    process:
      command: ['node', 'server.js']
      depends_on: [db]
";
    let err = Manifest::parse(yaml)
        .expect_err("a process depending on a container that publishes no port must be refused");
    let message = err.to_string();
    assert!(
        message.contains("worker") && message.contains("db"),
        "the message must name both the process `worker` and the container `db`, got: {message}"
    );
}

#[test]
fn empty_process_command_is_refused() {
    let yaml = r"
project:
  name: app
resources:
  worker:
    process:
      command: []
";
    let err = Manifest::parse(yaml).expect_err("an empty process command must be refused");
    let message = err.to_string();
    assert!(
        message.contains("worker"),
        "the message must name the resource `worker`, got: {message}"
    );
}

/// Control case: a reference to a process that does declare a `port` must be
/// accepted. Without this test, the three refusals above could be satisfied
/// by rejecting every process reference outright, port or not.
#[test]
fn reference_to_host_of_a_process_with_a_port_is_accepted() {
    let yaml = r#"
project:
  name: app
resources:
  worker:
    process:
      command: ["node", "server.js"]
      port: 4000
  api:
    container:
      image: alpine
      env:
        WORKER_HOST: "${resources.worker.host}"
"#;
    Manifest::parse(yaml).expect("a reference to a process that declares a port must be accepted");
}

#[test]
fn reference_to_port_of_a_process_with_a_port_is_accepted() {
    let yaml = r#"
project:
  name: app
resources:
  worker:
    process:
      command: ["node", "server.js"]
      port: 4000
  api:
    container:
      image: alpine
      env:
        WORKER_PORT: "${resources.worker.port}"
"#;
    Manifest::parse(yaml).expect("a `.port` reference to a process with a port must be accepted");
}

#[test]
fn process_port_zero_is_refused() {
    for port in ["0", "{ port: 0, scheme: tcp }"] {
        let yaml = format!(
            "project:
  name: app
resources:
  worker:
    process:
      command: [\"node\"]
      port: {port}
"
        );
        let err =
            Manifest::parse(&yaml).expect_err(&format!("process port `{port}` must be refused"));
        let mut text = err.to_string();
        let mut source = std::error::Error::source(&err);
        while let Some(cause) = source {
            text.push_str(" | ");
            text.push_str(&cause.to_string());
            source = cause.source();
        }
        assert!(
            text.contains("port `0` cannot be listened on; use 1 to 65535"),
            "unexpected message for `{port}`: {text}"
        );
    }
}

fn process_with_working_dir(working_dir: &str) -> String {
    format!(
        "project:
  name: app
resources:
  worker:
    process:
      command: [\"node\"]
      working_dir: '{working_dir}'
"
    )
}

#[test]
fn interpolated_process_working_dir_is_refused() {
    let err = Manifest::parse(&process_with_working_dir("${env.DIR}"))
        .expect_err("an interpolated process working_dir must be refused");
    match err {
        ManifestError::InterpolatedWorkingDir {
            resource,
            working_dir,
        } => {
            assert_eq!(resource, "worker");
            assert_eq!(working_dir, "${env.DIR}");
        }
        other => panic!("expected InterpolatedWorkingDir, got {other:?}"),
    }
}

#[test]
fn escaped_process_working_dir_is_refused() {
    let err = Manifest::parse(&process_with_working_dir("${{x}}"))
        .expect_err("an escaped process working_dir must be refused");
    assert!(
        matches!(err, ManifestError::InterpolatedWorkingDir { .. }),
        "expected InterpolatedWorkingDir, got {err:?}"
    );
}

#[test]
fn container_working_dir_is_still_interpolated() {
    let yaml = r#"
project:
  name: app
resources:
  api:
    container:
      image: alpine
      working_dir: "${env.X}"
"#;
    Manifest::parse(yaml).expect("a container working_dir stays interpolated");
}
