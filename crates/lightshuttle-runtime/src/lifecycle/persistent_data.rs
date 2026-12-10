//! Whether a resource keeps its data across runs.

use lightshuttle_manifest::{ResourceKind, Volume};

/// Whether the resource keeps its data across runs (a named or bind volume).
pub(super) fn has_persistent_data(kind: &ResourceKind) -> bool {
    match kind {
        ResourceKind::Postgres(config) => is_volume_persistent(config.volume.as_ref()),
        ResourceKind::Redis(config) => is_volume_persistent(config.volume.as_ref()),
        ResourceKind::Container(config) => !config.volumes.is_empty(),
        ResourceKind::Dockerfile(config) => !config.volumes.is_empty(),
        ResourceKind::Process(_) => false,
    }
}

/// An absent volume setting means the default auto-named volume.
fn is_volume_persistent(volume: Option<&Volume>) -> bool {
    match volume {
        None | Some(Volume::Named(_)) => true,
        Some(Volume::Boolean(is_enabled)) => *is_enabled,
    }
}

#[cfg(test)]
mod tests {
    use super::has_persistent_data;
    use lightshuttle_manifest::{ContainerConfig, PostgresConfig, ResourceKind, Volume};

    fn postgres_with(volume: Option<Volume>) -> ResourceKind {
        ResourceKind::Postgres(PostgresConfig {
            volume,
            ..PostgresConfig::default()
        })
    }

    fn container_with(volumes: &[&str]) -> ResourceKind {
        let mut config = ContainerConfig::new("alpine".to_owned());
        config.volumes = volumes.iter().map(|volume| (*volume).to_owned()).collect();
        ResourceKind::Container(config)
    }

    #[test]
    fn has_persistent_data_is_true_for_named_and_bind_volumes_only() {
        assert!(has_persistent_data(&postgres_with(None)), "default volume");
        assert!(has_persistent_data(&postgres_with(Some(Volume::Boolean(
            true
        )))));
        assert!(has_persistent_data(&postgres_with(Some(Volume::Named(
            "pgdata".to_owned()
        )))));
        assert!(has_persistent_data(&container_with(&[
            "data:/var/lib/data"
        ])));
        assert!(has_persistent_data(&container_with(&[
            "./data:/var/lib/data"
        ])));

        assert!(!has_persistent_data(&postgres_with(Some(Volume::Boolean(
            false
        )))));
        assert!(!has_persistent_data(&container_with(&[])));
    }
}
