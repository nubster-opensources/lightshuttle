//! Lowering of a manifest inside an instance scope: the primary instance
//! keeps its historical output, a fork names everything through its scope.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lightshuttle_manifest::{Manifest, ResourceKind};
use lightshuttle_spec::{
    ContainerSpec, ImageSource, InstanceKey, InstanceScope, ResourceSpec, VolumeSource,
    from_resource,
};

const FIXED_PASSWORD: &str = "fixed-password";

fn full_stack() -> Manifest {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join("03-full-stack")
        .join("lightshuttle.yml");
    let yaml = std::fs::read_to_string(&path).expect("example manifest is readable");
    let mut manifest = Manifest::parse(&yaml).expect("example manifest parses");
    for kind in manifest.resources.values_mut() {
        if let ResourceKind::Postgres(config) = kind {
            config.password = Some(FIXED_PASSWORD.to_owned());
        }
    }
    manifest
}

fn primary(project: &str) -> InstanceScope {
    InstanceScope::primary(project)
}

fn fork(project: &str) -> InstanceScope {
    let key = InstanceKey::parse("k").expect("valid key");
    InstanceScope::keyed(project, key, PathBuf::from("/w"))
}

/// Deterministic rendering of a container spec: the `env` map is sorted so
/// that the output does not depend on hash iteration order.
fn render(spec: &ContainerSpec) -> String {
    let env: BTreeMap<_, _> = spec.env.iter().collect();
    format!(
        "name={:?} project={:?} resource={:?} image={:?} env={:?} secrets={:?} ports={:?} \
         volumes={:?} entrypoint={:?} command={:?} healthcheck={:?} working_dir={:?}",
        spec.name,
        spec.scope().effective_name(),
        spec.resource,
        spec.image,
        env,
        spec.secret_env_keys,
        spec.ports,
        spec.volumes,
        spec.entrypoint,
        spec.command,
        spec.healthcheck,
        spec.working_dir,
    )
}

fn lower_all(manifest: &Manifest, scope: &InstanceScope) -> Vec<(String, ContainerSpec)> {
    manifest
        .resources
        .iter()
        .map(|(name, kind)| {
            let resolved = from_resource(scope, name, kind).expect("resource lowers");
            let ResourceSpec::Container(spec) = resolved.spec else {
                panic!("the example holds containers only");
            };
            (name.clone(), spec)
        })
        .collect()
}

/// Output of the lowering of `examples/03-full-stack` in the primary
/// instance, frozen from the code that preceded instance scopes.
const PRIMARY_GOLDEN: &[(&str, &str)] = &[
    (
        "api_db",
        r#"name="full-stack_api_db" project="full-stack" resource="api_db" image=Pull("postgres:16-alpine") env={"POSTGRES_DB": "api", "POSTGRES_PASSWORD": "fixed-password", "POSTGRES_USER": "postgres"} secrets={"POSTGRES_PASSWORD"} ports=[PortBinding { container_port: 5432, host_address: None, host_port: 5432, scheme: Tcp }] volumes=[VolumeBinding { source: Named("lightshuttle.full-stack.api_db.data"), target: "/var/lib/postgresql/data" }] entrypoint=None command=None healthcheck=Some(HealthcheckSpec { test: ["CMD", "pg_isready", "-U", "postgres"], interval: 5s, timeout: 3s, retries: 5, start_period: 5s }) working_dir=None"#,
    ),
    (
        "cache",
        r#"name="full-stack_cache" project="full-stack" resource="cache" image=Pull("redis:7-alpine") env={} secrets={} ports=[PortBinding { container_port: 6379, host_address: None, host_port: 6379, scheme: Tcp }] volumes=[VolumeBinding { source: Named("lightshuttle.full-stack.cache.data"), target: "/data" }] entrypoint=None command=Some([Literal("redis-server")]) healthcheck=Some(HealthcheckSpec { test: ["CMD-SHELL", "redis-cli ping | grep -q PONG"], interval: 5s, timeout: 3s, retries: 5, start_period: 5s }) working_dir=None"#,
    ),
    (
        "worker",
        r#"name="full-stack_worker" project="full-stack" resource="worker" image=Pull("alpine:3.20") env={"DATABASE_URL": "${resources.api_db.url}", "LOG_LEVEL": "${env.LOG_LEVEL:-info}", "REDIS_URL": "${resources.cache.url}"} secrets={"DATABASE_URL", "REDIS_URL"} ports=[] volumes=[] entrypoint=None command=Some([Literal("sh"), Literal("-c"), Literal("echo worker booting && sleep 3600")]) healthcheck=None working_dir=None"#,
    ),
    (
        "api",
        r#"name="full-stack_api" project="full-stack" resource="api" image=Build { context: "./apps/api", dockerfile: "Dockerfile", build_args: {}, target: Some("dev"), tag: "lightshuttle/full-stack_api:dev" } env={"DATABASE_URL": "${resources.api_db.url}", "REDIS_URL": "${resources.cache.url}"} secrets={"DATABASE_URL", "REDIS_URL"} ports=[PortBinding { container_port: 8080, host_address: None, host_port: 8080, scheme: Http }] volumes=[] entrypoint=None command=None healthcheck=None working_dir=None"#,
    ),
];

#[test]
fn primary_lowering_is_byte_identical() {
    let manifest = full_stack();
    let lowered = lower_all(&manifest, &primary("full-stack"));

    assert_eq!(lowered.len(), PRIMARY_GOLDEN.len());
    for ((name, spec), (expected_name, expected)) in lowered.iter().zip(PRIMARY_GOLDEN) {
        assert_eq!(name, expected_name);
        assert_eq!(&render(spec), expected, "resource `{name}` drifted");
    }
}

#[test]
fn a_fork_prefixes_every_name() {
    let manifest = full_stack();
    let lowered = lower_all(&manifest, &fork("full-stack"));

    for (name, spec) in &lowered {
        assert_eq!(spec.name, format!("full-stack.k_{name}"));
        assert_eq!(spec.scope().effective_name(), "full-stack.k");
        match &spec.image {
            ImageSource::Build { tag, .. } => {
                assert_eq!(tag, &format!("lightshuttle/full-stack.k_{name}:dev"));
            }
            ImageSource::Pull(_) => {}
        }
    }

    let managed: Vec<String> = lowered
        .iter()
        .filter(|(name, _)| name == "api_db" || name == "cache")
        .flat_map(|(_, spec)| spec.volumes.iter())
        .map(|binding| match &binding.source {
            VolumeSource::Named(volume) => volume.clone(),
            other => panic!("a managed volume is named, got {other:?}"),
        })
        .collect();
    assert_eq!(
        managed,
        vec![
            "lightshuttle.full-stack.k.api_db.data".to_owned(),
            "lightshuttle.full-stack.k.cache.data".to_owned(),
        ]
    );
}

#[test]
fn a_fork_publishes_every_host_port_as_zero() {
    let manifest = full_stack();
    let primary_specs = lower_all(&manifest, &primary("full-stack"));
    let fork_specs = lower_all(&manifest, &fork("full-stack"));

    let mut published = 0;
    for ((_, primary_spec), (_, fork_spec)) in primary_specs.iter().zip(&fork_specs) {
        assert_eq!(primary_spec.ports.len(), fork_spec.ports.len());
        for (primary_port, fork_port) in primary_spec.ports.iter().zip(&fork_spec.ports) {
            published += 1;
            assert_eq!(fork_port.host_port, 0);
            assert_eq!(fork_port.container_port, primary_port.container_port);
            assert_ne!(primary_port.host_port, 0);
        }
    }
    assert!(published > 0, "the example publishes ports");
}

#[test]
fn a_fork_never_writes_the_primary_named_volume() {
    let yaml = r"
project:
  name: shop
resources:
  web:
    container:
      image: alpine
      volumes:
        - cache:/data
        - ./src:/src
  db:
    postgres:
      version: '16'
      volume: pgdata
";
    let manifest = Manifest::parse(yaml).expect("manifest parses");
    let mounted = |scope: &InstanceScope, resource: &str| -> Vec<VolumeSource> {
        let kind = manifest.resources.get(resource).expect("resource exists");
        let resolved = from_resource(scope, resource, kind).expect("resource lowers");
        resolved
            .spec
            .as_container()
            .expect("a container")
            .volumes
            .iter()
            .map(|binding| binding.source.clone())
            .collect()
    };

    let in_primary = mounted(&primary("shop"), "web");
    assert!(matches!(&in_primary[0], VolumeSource::Named(name) if name == "cache"));

    let in_fork = mounted(&fork("shop"), "web");
    assert!(
        matches!(&in_fork[0], VolumeSource::Named(name) if name == "lightshuttle-vol.shop.k.cache")
    );
    assert!(matches!(&in_fork[1], VolumeSource::HostPath(_)));

    let database = mounted(&fork("shop"), "db");
    assert!(
        matches!(&database[0], VolumeSource::Named(name) if name == "lightshuttle-vol.shop.k.pgdata")
    );
}
