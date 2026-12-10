//! Drift guard for the interpolation field walk (#452).
//!
//! Every string field of a resource configuration must be either scanned by
//! `interpolatable_strings` and `environment_reference_strings`, or listed in
//! [`NOT_INTERPOLATED`] with the reason it is never interpolated. Adding a
//! string field to a configuration without making that choice fails these
//! tests.

use std::collections::BTreeSet;

use lightshuttle_manifest::{
    ContainerConfig, DockerfileConfig, Manifest, PostgresConfig, ProcessConfig, RedisConfig,
    ResourceKind,
};
use serde_json::Value;

/// Resource kinds covered by the guard.
const KIND_NAMES: [&str; 5] = ["container", "dockerfile", "postgres", "redis", "process"];

/// String leaves that are deliberately never interpolated, as normalised JSON
/// paths (array indices are dropped), with the reason.
const NOT_INTERPOLATED: &[(&str, &str)] = &[
    ("container.ports", "port mappings are literal and validated"),
    (
        "container.volumes",
        "volumes are literal, `${` is refused at validation",
    ),
    (
        "container.depends_on",
        "resource names, validated against the manifest",
    ),
    ("container.start", "start mode enumeration"),
    ("container.healthcheck.interval", "duration literal"),
    ("container.healthcheck.timeout", "duration literal"),
    ("container.healthcheck.start_period", "duration literal"),
    (
        "dockerfile.ports",
        "port mappings are literal and validated",
    ),
    (
        "dockerfile.volumes",
        "volumes are literal, `${` is refused at validation",
    ),
    (
        "dockerfile.depends_on",
        "resource names, validated against the manifest",
    ),
    ("dockerfile.start", "start mode enumeration"),
    ("dockerfile.healthcheck.interval", "duration literal"),
    ("dockerfile.healthcheck.timeout", "duration literal"),
    ("dockerfile.healthcheck.start_period", "duration literal"),
    ("postgres.version", "image tag selector, literal"),
    ("postgres.image", "managed image override, literal"),
    ("postgres.volume", "volume name, literal"),
    (
        "postgres.depends_on",
        "resource names, validated against the manifest",
    ),
    ("postgres.healthcheck.interval", "duration literal"),
    ("postgres.healthcheck.timeout", "duration literal"),
    ("postgres.healthcheck.start_period", "duration literal"),
    ("redis.version", "image tag selector, literal"),
    ("redis.image", "managed image override, literal"),
    ("redis.volume", "volume name, literal"),
    (
        "redis.depends_on",
        "resource names, validated against the manifest",
    ),
    ("redis.healthcheck.interval", "duration literal"),
    ("redis.healthcheck.timeout", "duration literal"),
    ("redis.healthcheck.start_period", "duration literal"),
    (
        "process.working_dir",
        "taken literally, `${` is refused at validation",
    ),
    (
        "process.depends_on",
        "resource names, validated against the manifest",
    ),
    ("process.start", "start mode enumeration"),
];

/// A fully populated manifest per resource kind, one unique sentinel per
/// string field. The resource under test is always named `subject`.
#[allow(
    clippy::too_many_lines,
    reason = "a data table of YAML fixtures, one per resource kind"
)]
fn fully_populated_resource(kind_name: &str) -> &'static str {
    match kind_name {
        "container" => {
            r#"
project:
  name: app
resources:
  other:
    redis: {}
  subject:
    container:
      image: "sentinel-container-image"
      ports: ["8080:80"]
      env:
        ENV_KEY: "sentinel-container-env"
      secrets:
        SECRET_KEY: "sentinel-container-secret"
      volumes: ["./sentinel-volume:/data"]
      entrypoint: ["sentinel-container-entrypoint"]
      command: ["sentinel-container-command"]
      working_dir: "sentinel-container-working-dir"
      healthcheck:
        test: ["CMD", "sentinel-container-probe"]
        interval: "10s"
        timeout: "5s"
        retries: 3
        start_period: "1s"
      depends_on: [other]
      start: manual
"#
        }
        "dockerfile" => {
            r#"
project:
  name: app
resources:
  other:
    redis: {}
  subject:
    dockerfile:
      context: "sentinel-dockerfile-context"
      dockerfile: "sentinel-dockerfile-file"
      build_args:
        ARG_KEY: "sentinel-dockerfile-build-arg"
      target: "sentinel-dockerfile-target"
      ports: ["8080:80"]
      env:
        ENV_KEY: "sentinel-dockerfile-env"
      secrets:
        SECRET_KEY: "sentinel-dockerfile-secret"
      volumes: ["./sentinel-volume:/data"]
      entrypoint: ["sentinel-dockerfile-entrypoint"]
      command: ["sentinel-dockerfile-command"]
      working_dir: "sentinel-dockerfile-working-dir"
      healthcheck:
        test: ["CMD", "sentinel-dockerfile-probe"]
        interval: "10s"
        timeout: "5s"
        retries: 3
        start_period: "1s"
      depends_on: [other]
      start: manual
"#
        }
        "postgres" => {
            r#"
project:
  name: app
resources:
  other:
    redis: {}
  subject:
    postgres:
      version: "16"
      image: "sentinel-postgres-image"
      database: "sentinel_postgres_database"
      user: "sentinel_postgres_user"
      password: "sentinel-postgres-password"
      port: 5432
      volume: "sentinel-postgres-volume"
      healthcheck:
        test: ["CMD", "sentinel-postgres-probe"]
        interval: "10s"
        timeout: "5s"
        retries: 3
        start_period: "1s"
      depends_on: [other]
"#
        }
        "redis" => {
            r#"
project:
  name: app
resources:
  other:
    postgres: {}
  subject:
    redis:
      version: "7"
      image: "sentinel-redis-image"
      password: "sentinel-redis-password"
      port: 6379
      volume: "sentinel-redis-volume"
      healthcheck:
        test: ["CMD", "sentinel-redis-probe"]
        interval: "10s"
        timeout: "5s"
        retries: 3
        start_period: "1s"
      depends_on: [other]
"#
        }
        "process" => {
            r#"
project:
  name: app
resources:
  other:
    redis: {}
  subject:
    process:
      command: ["sentinel-process-command"]
      working_dir: "sentinel-process-working-dir"
      env:
        ENV_KEY: "sentinel-process-env"
      port: 4000
      depends_on: [other]
      start: manual
"#
        }
        other => panic!("unknown resource kind {other}"),
    }
}

/// Property names of the configuration schema for a kind.
fn schema_property_names(kind_name: &str) -> BTreeSet<String> {
    let schema = match kind_name {
        "container" => schemars::schema_for!(ContainerConfig),
        "dockerfile" => schemars::schema_for!(DockerfileConfig),
        "postgres" => schemars::schema_for!(PostgresConfig),
        "redis" => schemars::schema_for!(RedisConfig),
        "process" => schemars::schema_for!(ProcessConfig),
        other => panic!("unknown resource kind {other}"),
    };
    let value = serde_json::to_value(&schema).expect("schema serialises");
    value["properties"]
        .as_object()
        .expect("config schema has properties")
        .keys()
        .cloned()
        .collect()
}

/// Every string leaf of the serialised resource, with its normalised JSON path
/// (object keys joined by dots, array indices dropped).
fn string_leaves(resource: &ResourceKind) -> Vec<(String, String)> {
    fn walk(value: &Value, path: &str, out: &mut Vec<(String, String)>) {
        match value {
            Value::String(text) => out.push((path.to_owned(), text.clone())),
            Value::Array(items) => {
                for item in items {
                    walk(item, path, out);
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    let child = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    walk(item, &child, out);
                }
            }
            _ => {}
        }
    }
    let value = serde_json::to_value(resource).expect("resource serialises");
    let mut out = Vec::new();
    walk(&value, "", &mut out);
    out
}

fn subject(kind_name: &str) -> ResourceKind {
    let manifest = Manifest::parse(fully_populated_resource(kind_name))
        .unwrap_or_else(|error| panic!("fixture for {kind_name} must parse: {error}"));
    manifest.resources["subject"].clone()
}

fn is_excluded(path: &str) -> bool {
    NOT_INTERPOLATED
        .iter()
        .any(|(excluded, _)| *excluded == path)
}

/// Map-valued fields (`env`, `secrets`, `build_args`) are keyed by user data,
/// so their leaves are matched on the field path, which is the first three
/// segments at most. They are always scanned, never excluded.
fn assert_every_leaf_is_covered(kind_name: &str, scanned: &[String], source: &str) {
    let resource = subject(kind_name);
    for (path, leaf) in string_leaves(&resource) {
        assert!(
            scanned.contains(&leaf) || is_excluded(&path),
            "{kind_name}: string field `{path}` ({leaf}) is neither returned by {source} \
             nor listed in NOT_INTERPOLATED"
        );
    }
    for (excluded, reason) in NOT_INTERPOLATED {
        if excluded.starts_with(kind_name) {
            assert!(!reason.is_empty(), "{excluded} needs a written reason");
        }
    }
}

#[test]
fn every_schema_property_is_populated_in_the_fixture() {
    for kind_name in KIND_NAMES {
        let value: Value = serde_norway::from_str(fully_populated_resource(kind_name))
            .expect("fixture is valid YAML");
        let populated: BTreeSet<String> = value["resources"]["subject"][kind_name]
            .as_object()
            .unwrap_or_else(|| panic!("{kind_name} fixture has a mapping body"))
            .keys()
            .cloned()
            .collect();
        let missing: Vec<String> = schema_property_names(kind_name)
            .difference(&populated)
            .cloned()
            .collect();
        assert!(
            missing.is_empty(),
            "{kind_name}: schema properties {missing:?} are absent from the fixture; \
             populate them and scan or exclude the new field"
        );
    }
}

#[test]
fn every_string_leaf_is_scanned_or_explicitly_excluded() {
    for kind_name in KIND_NAMES {
        let scanned = subject(kind_name).interpolatable_strings();
        assert_every_leaf_is_covered(kind_name, &scanned, "interpolatable_strings");
    }
}

#[test]
fn environment_reference_strings_covers_every_scanned_leaf() {
    for kind_name in KIND_NAMES {
        let scanned = subject(kind_name).environment_reference_strings();
        assert_every_leaf_is_covered(kind_name, &scanned, "environment_reference_strings");
    }
}
