//! Unit tests for the manifest-to-spec conversion. No Docker daemon
//! required.

use lightshuttle_manifest::Manifest;
use lightshuttle_runtime::InstanceScope;
use lightshuttle_runtime::{Argument, ImageSource, VolumeSource, from_resource};

const MANIFEST: &str = r#"
project:
  name: app
resources:
  api_db:
    postgres:
      version: "16"
  cache:
    redis:
      version: "7"
      password: "s3cret"
  api:
    container:
      image: my-org/api:1.0
      ports:
        - 8080
        - "9090:9090"
      env:
        LEVEL: info
      secrets:
        DATABASE_URL: postgres://user:password@db/app
"#;

#[test]
fn postgres_resolves_defaults() {
    let manifest = Manifest::parse(MANIFEST).expect("parses");
    let kind = manifest.resources.get("api_db").expect("api_db exists");
    let resolved =
        from_resource(&InstanceScope::primary("app"), "api_db", kind).expect("spec built");
    let spec = resolved
        .spec
        .as_container()
        .expect("resolved to a container");

    assert_eq!(spec.name, "app_api_db");
    assert!(matches!(spec.image, ImageSource::Pull(ref s) if s == "postgres:16-alpine"));
    // Database name auto-derived from resource name.
    assert_eq!(
        spec.env.get("POSTGRES_DB").map(String::as_str),
        Some("api_db")
    );
    assert_eq!(
        spec.env.get("POSTGRES_USER").map(String::as_str),
        Some("postgres")
    );
    assert!(spec.env.contains_key("POSTGRES_PASSWORD"));
    assert_eq!(spec.ports.len(), 1);
    assert_eq!(spec.ports[0].container_port, 5432);
    assert_eq!(spec.ports[0].host_port, 5432);
    // Managed named volume by default.
    assert_eq!(spec.volumes.len(), 1);
    assert!(
        matches!(&spec.volumes[0].source, VolumeSource::Named(name) if name == "lightshuttle.app.api_db.data")
    );
    assert_eq!(spec.volumes[0].target, "/var/lib/postgresql/data");
    // Default healthcheck materialised.
    assert!(spec.healthcheck.is_some());
}

#[test]
fn postgres_exposes_outputs() {
    let manifest = Manifest::parse(MANIFEST).expect("parses");
    let kind = manifest.resources.get("api_db").expect("api_db exists");
    let resolved =
        from_resource(&InstanceScope::primary("app"), "api_db", kind).expect("spec built");
    let outputs = &resolved.outputs;

    assert_eq!(outputs.get("host").map(String::as_str), Some("api_db"));
    assert_eq!(outputs.get("port").map(String::as_str), Some("5432"));
    assert_eq!(outputs.get("user").map(String::as_str), Some("postgres"));
    assert_eq!(outputs.get("database").map(String::as_str), Some("api_db"));
    let url = outputs.get("url").expect("url exposed");
    assert!(url.starts_with("postgres://postgres:"));
    assert!(url.ends_with("@api_db:5432/api_db"));
}

/// The redis password must never sit as plain text inside the container
/// `command`: it travels through `env` under `REDIS_PASSWORD`, and the
/// command carries only a reference to that key
/// ([`Argument::Secret`]). This is what keeps `lightshuttle export`
/// (`lightshuttle-export`, which redacts `env` but previously could not see
/// inside `command`) from leaking it into Compose, Kubernetes or Helm.
#[test]
fn redis_command_references_its_password_through_env() {
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let kind = manifest.resources.get("cache").unwrap();
    let resolved =
        from_resource(&InstanceScope::primary("app"), "cache", kind).expect("spec built");
    let spec = resolved
        .spec
        .as_container()
        .expect("resolved to a container");

    assert_eq!(spec.name, "app_cache");
    assert!(matches!(spec.image, ImageSource::Pull(ref s) if s == "redis:7-alpine"));
    let command = spec.command.as_ref().expect("redis carries a command");
    assert_eq!(command[0], Argument::literal("redis-server"));
    assert!(
        command
            .iter()
            .any(|a| *a == Argument::literal("--requirepass"))
    );
    assert!(
        command
            .iter()
            .any(|a| *a == Argument::secret("REDIS_PASSWORD")),
        "the command must reference the environment key, not the plain password, got {command:?}"
    );
    assert!(
        !command.iter().any(|a| *a == Argument::literal("s3cret")),
        "the plain password must never appear in the command, got {command:?}"
    );
    assert_eq!(
        spec.env.get("REDIS_PASSWORD").map(String::as_str),
        Some("s3cret")
    );
    assert!(spec.secret_env_keys.contains("REDIS_PASSWORD"));
    assert_eq!(spec.ports[0].container_port, 6379);
}

#[test]
fn redis_exposes_outputs() {
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let kind = manifest.resources.get("cache").unwrap();
    let resolved =
        from_resource(&InstanceScope::primary("app"), "cache", kind).expect("spec built");
    let outputs = &resolved.outputs;

    assert_eq!(outputs.get("host").map(String::as_str), Some("cache"));
    assert_eq!(outputs.get("port").map(String::as_str), Some("6379"));
    assert_eq!(outputs.get("password").map(String::as_str), Some("s3cret"));
    assert_eq!(
        outputs.get("url").map(String::as_str),
        Some("redis://:s3cret@cache:6379")
    );
}

#[test]
fn container_keeps_explicit_image_and_ports() {
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let kind = manifest.resources.get("api").unwrap();
    let resolved = from_resource(&InstanceScope::primary("app"), "api", kind).expect("spec built");
    let spec = resolved
        .spec
        .as_container()
        .expect("resolved to a container");

    assert_eq!(spec.name, "app_api");
    assert!(matches!(spec.image, ImageSource::Pull(ref s) if s == "my-org/api:1.0"));
    assert_eq!(spec.env.get("LEVEL").map(String::as_str), Some("info"));
    assert_eq!(
        spec.env.get("DATABASE_URL").map(String::as_str),
        Some("postgres://user:password@db/app")
    );
    assert!(spec.secret_env_keys.contains("DATABASE_URL"));
    assert!(!spec.secret_env_keys.contains("LEVEL"));
    // Short form 8080 maps host = container.
    assert!(
        spec.ports
            .iter()
            .any(|p| p.container_port == 8080 && p.host_port == 8080)
    );
    // Full form "9090:9090".
    assert!(spec.ports.iter().any(|p| p.container_port == 9090));
}

#[test]
fn container_exposes_host_and_ports() {
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let kind = manifest.resources.get("api").unwrap();
    let resolved = from_resource(&InstanceScope::primary("app"), "api", kind).expect("spec built");
    let outputs = &resolved.outputs;

    assert_eq!(outputs.get("host").map(String::as_str), Some("api"));
    // Ports are comma-separated container-side numbers.
    let ports = outputs.get("ports").expect("ports exposed");
    assert!(ports.split(',').any(|p| p == "8080"));
    assert!(ports.split(',').any(|p| p == "9090"));
}

#[test]
fn dockerfile_produces_build_image_source() {
    let manifest = Manifest::parse(
        r"
project:
  name: app
resources:
  frontend:
    dockerfile:
      context: ./apps/frontend
      target: dev
",
    )
    .unwrap();
    let kind = manifest.resources.get("frontend").unwrap();
    let resolved =
        from_resource(&InstanceScope::primary("app"), "frontend", kind).expect("spec built");
    let spec = resolved
        .spec
        .as_container()
        .expect("resolved to a container");

    assert_eq!(spec.name, "app_frontend");
    match &spec.image {
        ImageSource::Build {
            context,
            dockerfile,
            target,
            tag,
            ..
        } => {
            assert_eq!(context, "./apps/frontend");
            assert_eq!(dockerfile, "Dockerfile");
            assert_eq!(target.as_deref(), Some("dev"));
            assert_eq!(tag, "lightshuttle/app_frontend:dev");
        }
        ImageSource::Pull(_) => panic!("expected ImageSource::Build, got Pull"),
    }
}
