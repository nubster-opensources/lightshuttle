//! Manifest-level wiring of the bundled OpenTelemetry collector.
//!
//! This module adds the collector as a `container` resource to the manifest
//! and injects standard `OTel` environment keys into every existing
//! application resource, `container`, `dockerfile` and `process` alike,
//! without overriding user-defined values.
//!
//! A `process` receives a different endpoint from a container, and that
//! difference is the whole reason this module has a `process` arm at all. See
//! [`inject_into_resources`].

use indexmap::IndexMap;
use lightshuttle_manifest::model::{ContainerConfig, ResourceKind};
use lightshuttle_manifest::{Manifest, ObservabilityConfig, PortMapping};
use lightshuttle_runtime::{InstanceScope, LOOPBACK_ADDRESS};

use crate::config::{CollectorConfig, OTLP_GRPC_CONTAINER_PORT, SYNTHETIC_RESOURCE_NAME};

const OTEL_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
const OTEL_SERVICE_NAME: &str = "OTEL_SERVICE_NAME";
const OTEL_RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";

/// Check whether OpenTelemetry is enabled for the manifest.
///
/// Returns `true` by default; returns `false` only if the manifest
/// explicitly sets `observability.otel.enabled: false`.
///
/// Use this to decide whether to call [`augment_manifest`].
///
/// # Example
///
/// ```
/// use lightshuttle_otel::is_enabled;
/// use lightshuttle_manifest::Manifest;
///
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let manifest = Manifest::parse(r#"
/// project:
///   name: app
/// resources:
///   server:
///     container:
///       image: myapp
/// "#)?;
/// assert!(is_enabled(&manifest));  // OTel enabled by default
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn is_enabled(manifest: &Manifest) -> bool {
    let observability = manifest
        .observability
        .as_ref()
        .unwrap_or(&ObservabilityConfig { otel: None });
    let otel = observability.otel.as_ref();
    otel.and_then(|o| o.enabled).unwrap_or(true)
}

/// Augment a manifest with the bundled OpenTelemetry collector in place.
///
/// Modifies the manifest to:
/// - Prepend an OpenTelemetry collector `container` resource at the head of the
///   resources map (so it starts first in topological order).
/// - Inject standard OpenTelemetry environment keys (`OTEL_EXPORTER_OTLP_ENDPOINT`,
///   `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`) into every `container`
///   and `dockerfile` resource, without overriding any user-defined values.
/// - Add an implicit `depends_on: lightshuttle_otel` to each instrumented
///   resource, ensuring the collector starts before its dependents.
///
/// # Protection
///
/// If the manifest already declares a resource named [`SYNTHETIC_RESOURCE_NAME`]
/// (reserved), augmentation is skipped entirely. This prevents accidentally
/// overwriting a user-defined resource and avoids self-referential dependencies.
/// A warning is logged in this case.
///
/// # Example
///
/// ```
/// use lightshuttle_otel::{CollectorConfig, augment_manifest};
/// use lightshuttle_manifest::Manifest;
///
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let mut manifest = Manifest::parse(r#"
/// project:
///   name: myapp
/// resources:
///   api:
///     container:
///       image: myapp/api
/// "#)?;
///
/// let config = CollectorConfig::defaults();
/// augment_manifest(&mut manifest, &config);
///
/// assert_eq!(manifest.resources.len(), 2);  // api + collector
/// # Ok(())
/// # }
/// ```
pub fn augment_manifest(manifest: &mut Manifest, config: &CollectorConfig) {
    let scope = InstanceScope::primary(&manifest.project.name);
    augment_manifest_for_scope(manifest, config, &scope);
}

/// Augment a manifest with the bundled collector, for the instance `scope`.
///
/// [`augment_manifest`] is this function in the primary instance, and renders
/// exactly what it always did. A fork differs in what a native `process`
/// resource is told:
///
/// - The collector of the primary publishes its OTLP port on the host
///   loopback under the well-known number. A process of a fork that was
///   handed that address would send its traces to the primary's collector, and
///   an OTLP exporter drops what it cannot deliver without a word. The
///   endpoint of a fork process is a reference to the collector of its own
///   instance, `${resources.lightshuttle_otel.*}`, which resolves to the host
///   port the daemon really bound, or fails the start when none was.
/// - The collector of a fork declares its gRPC port, so that the daemon binds
///   a free one on the host loopback and the reference has a port to name. The
///   host ports of the collector of the primary are not touched.
///
/// A container of a fork keeps the network alias of the collector: it is the
/// same in every instance, and each instance has its own network.
///
/// A variable already declared by the user is never overwritten.
pub fn augment_manifest_for_scope(
    manifest: &mut Manifest,
    config: &CollectorConfig,
    scope: &InstanceScope,
) {
    if manifest.resources.contains_key(SYNTHETIC_RESOURCE_NAME) {
        tracing::warn!(
            reserved = SYNTHETIC_RESOURCE_NAME,
            "manifest declares a resource using the reserved OTel collector name; skipping OTel augmentation"
        );
        return;
    }
    inject_into_resources(manifest, config, scope);
    prepend_collector_resource(manifest, config, scope);
}

fn inject_into_resources(manifest: &mut Manifest, config: &CollectorConfig, scope: &InstanceScope) {
    let endpoint = format!(
        "http://{host}:{port}",
        host = config.hostname(),
        port = config.otlp_grpc_port,
    );
    // Only a fork publishes its collector on the host loopback. The primary
    // collector publishes nothing (#444), so a process of the primary is given
    // a loopback address, under the well-known number, that nothing listens
    // on. The constant is taken from the crate that owns the
    // reference-rendering table rather than written again here, so the two
    // cannot drift.
    //
    // A fork does not know that number: its collector is published on a port
    // the daemon chooses. It names the collector by reference instead, and the
    // rendering of a process consumer fills in the loopback address and the
    // port read back.
    let process_endpoint = if scope.remaps_host_ports() {
        let collector = SYNTHETIC_RESOURCE_NAME;
        format!("http://${{resources.{collector}.host}}:${{resources.{collector}.port}}")
    } else {
        format!(
            "http://{host}:{port}",
            host = LOOPBACK_ADDRESS,
            port = config.otlp_grpc_port,
        )
    };

    for (resource_name, kind) in &mut manifest.resources {
        match kind {
            ResourceKind::Container(cfg) => {
                inject_env(&mut cfg.env, &endpoint, resource_name);
                push_dep(&mut cfg.depends_on, SYNTHETIC_RESOURCE_NAME.to_owned());
            }
            ResourceKind::Dockerfile(cfg) => {
                inject_env(&mut cfg.env, &endpoint, resource_name);
                push_dep(&mut cfg.depends_on, SYNTHETIC_RESOURCE_NAME.to_owned());
            }
            // postgres/redis use canned commands and ignore `OTel` env.
            ResourceKind::Postgres(_) | ResourceKind::Redis(_) => {}
            // A process is application code and does emit traces, so it is
            // injected like a container. Not with this endpoint, though: it
            // names the collector through the project network's DNS, which a
            // native process does not resolve. It reaches the collector on
            // the loopback address and the published OTLP port instead. The
            // distinction matters because the failure is silent: an OTLP
            // exporter that cannot reach its collector drops its batches
            // without bringing the program down, so the developer would see
            // the process run and the traces never arrive.
            ResourceKind::Process(cfg) => {
                inject_env(&mut cfg.env, &process_endpoint, resource_name);
                push_dep(&mut cfg.depends_on, SYNTHETIC_RESOURCE_NAME.to_owned());
            }
        }
    }
}

fn inject_env(env: &mut IndexMap<String, String>, endpoint: &str, service: &str) {
    env.entry(OTEL_ENDPOINT.to_owned())
        .or_insert_with(|| endpoint.to_owned());
    env.entry(OTEL_SERVICE_NAME.to_owned())
        .or_insert_with(|| service.to_owned());
    env.entry(OTEL_RESOURCE_ATTRIBUTES.to_owned())
        .or_insert_with(|| format!("service.name={service},deployment.environment=local"));
}

fn push_dep(deps: &mut Vec<String>, name: String) {
    if !deps.iter().any(|d| d == &name) {
        deps.push(name);
    }
}

fn prepend_collector_resource(
    manifest: &mut Manifest,
    config: &CollectorConfig,
    scope: &InstanceScope,
) {
    let mut collector = ContainerConfig::new(config.image.clone());
    if scope.remaps_host_ports() {
        // On the loopback only, like every published port of a project. The
        // host side is replaced by a port the daemon chooses.
        collector.ports = vec![PortMapping::Mapping(format!(
            "{LOOPBACK_ADDRESS}:{host}:{container}",
            host = config.otlp_grpc_port,
            container = OTLP_GRPC_CONTAINER_PORT,
        ))];
    }

    // Reinsert every existing resource so the collector lands first.
    let existing: Vec<(String, ResourceKind)> = manifest
        .resources
        .drain(..)
        .collect::<Vec<_>>()
        .into_iter()
        .collect();

    manifest.resources.insert(
        SYNTHETIC_RESOURCE_NAME.to_owned(),
        ResourceKind::Container(collector),
    );
    for (name, kind) in existing {
        manifest.resources.insert(name, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightshuttle_manifest::Manifest;

    fn parse(yaml: &str) -> Manifest {
        Manifest::parse(yaml).expect("manifest parses")
    }

    #[test]
    fn is_enabled_defaults_to_true_when_section_absent() {
        let manifest = parse(
            r"
project:
  name: app
resources:
  api:
    container:
      image: alpine
",
        );
        assert!(is_enabled(&manifest));
    }

    #[test]
    fn is_enabled_is_false_only_when_explicit() {
        let manifest = parse(
            r"
project:
  name: app
observability:
  otel:
    enabled: false
resources:
  api:
    container:
      image: alpine
",
        );
        assert!(!is_enabled(&manifest));
    }

    #[test]
    fn augment_prepends_collector_and_injects_env() {
        let mut manifest = parse(
            r"
project:
  name: demo
resources:
  api:
    container:
      image: alpine
",
        );
        let cfg = CollectorConfig::defaults();
        augment_manifest(&mut manifest, &cfg);

        let names: Vec<&str> = manifest.resources.keys().map(String::as_str).collect();
        assert_eq!(names.first().copied(), Some(SYNTHETIC_RESOURCE_NAME));
        assert!(names.contains(&"api"));

        let api = manifest.resources.get("api").expect("api resource");
        let ResourceKind::Container(api) = api else {
            panic!("expected container resource");
        };
        assert_eq!(
            api.env.get(OTEL_ENDPOINT).map(String::as_str),
            Some("http://lightshuttle_otel:4317")
        );
        assert_eq!(
            api.env.get(OTEL_SERVICE_NAME).map(String::as_str),
            Some("api")
        );
        assert!(api.depends_on.iter().any(|d| d == SYNTHETIC_RESOURCE_NAME));
    }

    #[test]
    fn augment_does_not_override_user_env() {
        let mut manifest = parse(
            r"
project:
  name: demo
resources:
  api:
    container:
      image: alpine
      env:
        OTEL_SERVICE_NAME: custom-service
",
        );
        let cfg = CollectorConfig::defaults();
        augment_manifest(&mut manifest, &cfg);

        let api = manifest.resources.get("api").expect("api resource");
        let ResourceKind::Container(api) = api else {
            panic!("expected container resource");
        };
        assert_eq!(
            api.env.get(OTEL_SERVICE_NAME).map(String::as_str),
            Some("custom-service")
        );
    }

    #[test]
    fn augment_skips_when_user_owns_the_reserved_name() {
        let mut manifest = parse(
            r"
project:
  name: demo
resources:
  lightshuttle_otel:
    container:
      image: my/own-collector:1.0
",
        );
        let cfg = CollectorConfig::defaults();
        augment_manifest(&mut manifest, &cfg);

        // The user resource is untouched: same count, same image, no
        // self-referential depends_on.
        assert_eq!(manifest.resources.len(), 1);
        let owned = manifest
            .resources
            .get(SYNTHETIC_RESOURCE_NAME)
            .expect("user resource preserved");
        let ResourceKind::Container(owned) = owned else {
            panic!("expected container resource");
        };
        assert_eq!(owned.image, "my/own-collector:1.0");
        assert!(owned.depends_on.is_empty());
    }
}
