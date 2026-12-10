//! Whether a resource keeps its data across runs.

use lightshuttle_manifest::ResourceKind;

/// Whether the resource keeps its data across runs (a named or bind volume).
pub(super) fn has_persistent_data(_kind: &ResourceKind) -> bool {
    false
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
