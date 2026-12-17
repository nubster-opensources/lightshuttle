//! OpenTelemetry collector configuration and container spec generation.

use lightshuttle_runtime::InstanceScope;
use lightshuttle_runtime::{ContainerSpec, ImageSource, PortBinding};

/// Reserved resource name for the bundled collector inside the lifecycle plan.
///
/// This name is stable and follows the LightShuttle naming convention
/// (`project_lightshuttle_otel`), so dependents can refer to the collector
/// via standard manifest interpolation: `${resources.lightshuttle_otel.host}`.
/// Manifest augmentation skips silently if a user resource already owns this name.
pub const SYNTHETIC_RESOURCE_NAME: &str = "lightshuttle_otel";

/// Default OTLP gRPC port (collector receiver).
const DEFAULT_OTLP_GRPC_PORT: u16 = 4317;

/// Port the collector listens on for OTLP gRPC inside its container.
pub(crate) const OTLP_GRPC_CONTAINER_PORT: u16 = DEFAULT_OTLP_GRPC_PORT;

/// Default OTLP HTTP port (collector receiver).
const DEFAULT_OTLP_HTTP_PORT: u16 = 4318;

/// Default collector image, pinned to a known-good tag.
const DEFAULT_IMAGE: &str = "otel/opentelemetry-collector:0.108.0";

/// Strongly-typed configuration of the bundled OpenTelemetry collector.
///
/// Encapsulates the container image, OTLP gRPC port, and OTLP HTTP port
/// published by the collector. All fields are public so callers can override
/// individual knobs (e.g. custom image tag, different port mapping) without
/// recreating the whole value.
///
/// # Example
///
/// Use defaults, then customize:
///
/// ```
/// use lightshuttle_otel::CollectorConfig;
///
/// let mut config = CollectorConfig::defaults();
/// config.otlp_grpc_port = 5317;  // Custom gRPC port
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorConfig {
    /// Container image of the collector (e.g. `otel/opentelemetry-collector:0.108.0`).
    pub image: String,
    /// Host-side OTLP gRPC port published by the collector.
    pub otlp_grpc_port: u16,
    /// Host-side OTLP HTTP port published by the collector.
    pub otlp_http_port: u16,
}

impl CollectorConfig {
    /// Sensible defaults: official upstream image, OTLP gRPC on port 4317, OTLP HTTP on port 4318.
    ///
    /// # Example
    ///
    /// ```
    /// use lightshuttle_otel::CollectorConfig;
    ///
    /// let config = CollectorConfig::defaults();
    /// assert_eq!(config.otlp_grpc_port, 4317);
    /// assert_eq!(config.otlp_http_port, 4318);
    /// ```
    #[must_use]
    pub fn defaults() -> Self {
        Self {
            image: DEFAULT_IMAGE.to_owned(),
            otlp_grpc_port: DEFAULT_OTLP_GRPC_PORT,
            otlp_http_port: DEFAULT_OTLP_HTTP_PORT,
        }
    }

    /// The in-network hostname the collector advertises: its network alias,
    /// the same for every instance of a project.
    ///
    /// This hostname is used when injecting `OTEL_EXPORTER_OTLP_ENDPOINT` into dependents.
    ///
    /// # Example
    ///
    /// ```
    /// use lightshuttle_otel::CollectorConfig;
    ///
    /// let config = CollectorConfig::defaults();
    /// assert_eq!(config.hostname(), "lightshuttle_otel");
    /// ```
    #[must_use]
    pub fn hostname(&self) -> &'static str {
        SYNTHETIC_RESOURCE_NAME
    }

    /// Materialize into a [`ContainerSpec`] runnable by [`lightshuttle_runtime`].
    ///
    /// Builds a container spec with:
    /// - OTLP gRPC receiver listening on the configured `otlp_grpc_port`.
    /// - OTLP HTTP receiver listening on the configured `otlp_http_port`.
    /// - Both ports bound to localhost (127.0.0.1) only.
    /// - Built-in default configuration mode (`--config=builtin:default-config`).
    /// - No healthcheck probe (the built-in config does not enable the `health_check` extension,
    ///   and masking a crash would be worse than surfacing it via container exit status).
    ///
    /// # Example
    ///
    /// ```
    /// use lightshuttle_otel::CollectorConfig;
    /// use lightshuttle_runtime::InstanceScope;
    ///
    /// let config = CollectorConfig::defaults();
    /// let spec = config.to_container_spec(&InstanceScope::primary("myapp"));
    /// assert_eq!(spec.name, "myapp_lightshuttle_otel");
    /// assert_eq!(spec.ports.len(), 2);
    /// ```
    #[must_use]
    pub fn to_container_spec(&self, scope: &InstanceScope) -> ContainerSpec {
        // No Docker healthcheck. The previous `... || exit 0` probe
        // always reported healthy and masked a crashed collector. The
        // collector image runs `--config=builtin:default-config`,
        // which does not enable the health_check extension, so there
        // is no reliable HTTP probe to target. A crash is instead
        // surfaced through the container exit status: `wait_healthy`
        // observes a stopped container and fails rather than passing
        // a dead collector off as healthy.
        let mut spec = ContainerSpec::new(
            scope.container_name(SYNTHETIC_RESOURCE_NAME),
            scope.clone(),
            SYNTHETIC_RESOURCE_NAME.to_owned(),
            ImageSource::Pull(self.image.clone()),
        );
        spec.ports = vec![
            PortBinding::new(
                DEFAULT_OTLP_GRPC_PORT,
                Some("127.0.0.1".to_owned()),
                self.otlp_grpc_port,
                lightshuttle_manifest::PortScheme::Http,
            ),
            PortBinding::new(
                DEFAULT_OTLP_HTTP_PORT,
                Some("127.0.0.1".to_owned()),
                self.otlp_http_port,
                lightshuttle_manifest::PortScheme::Http,
            ),
        ];
        spec
    }
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self::defaults()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_otlp_standard_ports() {
        let cfg = CollectorConfig::defaults();
        assert_eq!(cfg.otlp_grpc_port, 4317);
        assert_eq!(cfg.otlp_http_port, 4318);
        assert!(cfg.image.starts_with("otel/opentelemetry-collector"));
    }

    #[test]
    fn hostname_is_the_collector_alias() {
        let cfg = CollectorConfig::defaults();
        assert_eq!(cfg.hostname(), "lightshuttle_otel");
    }

    #[test]
    fn to_container_spec_publishes_both_otlp_ports() {
        let cfg = CollectorConfig::defaults();
        let spec = cfg.to_container_spec(&InstanceScope::primary("demo"));

        assert_eq!(spec.name, "demo_lightshuttle_otel");
        assert_eq!(spec.scope().effective_name(), "demo");
        assert_eq!(spec.resource, "lightshuttle_otel");
        assert_eq!(spec.ports.len(), 2);
        let host_ports: Vec<u16> = spec.ports.iter().map(|p| p.host_port).collect();
        assert!(host_ports.contains(&4317));
        assert!(host_ports.contains(&4318));
    }

    #[test]
    fn a_fork_collector_is_named_and_scoped_by_its_instance() {
        let key = lightshuttle_runtime::InstanceKey::parse("k").expect("a valid key");
        let scope = InstanceScope::keyed("demo", key, std::path::PathBuf::from("/work/tree"));

        let spec = CollectorConfig::defaults().to_container_spec(&scope);

        assert_eq!(spec.name, "demo.k_lightshuttle_otel");
        assert_eq!(spec.scope().effective_name(), "demo.k");
    }
}
