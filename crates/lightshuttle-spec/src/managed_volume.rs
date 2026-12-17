//! Naming of the data volume LightShuttle manages for a resource.

/// Prefix of every volume the runtime creates for a managed resource.
pub const MANAGED_VOLUME_PREFIX: &str = "lightshuttle.";

/// Deterministic name of the data volume of a managed resource:
/// `lightshuttle.<project>.<resource>.data`. The dot cannot appear in a
/// project or resource name, so two resources never share a name.
#[must_use]
pub fn managed_volume_name(project: &str, resource: &str) -> String {
    format!("{MANAGED_VOLUME_PREFIX}{project}.{resource}.data")
}

#[cfg(test)]
mod tests {
    use super::managed_volume_name;
    use crate::{InstanceScope, VolumeSource, from_resource};
    use lightshuttle_manifest::{Manifest, ResourceKind};

    const POSTGRES_TARGET: &str = "/var/lib/postgresql/data";

    fn manifest(resource: &str) -> ResourceKind {
        let yaml = format!("project:\n  name: p\nresources:\n  db:\n{resource}");
        let parsed = Manifest::parse(&yaml).expect("manifest parses");
        parsed.resources.get("db").expect("db exists").clone()
    }

    fn only_binding(kind: &ResourceKind) -> (VolumeSource, String) {
        let resolved =
            from_resource(&InstanceScope::primary("p"), "db", kind).expect("spec resolves");
        let spec = match resolved.spec {
            crate::ResourceSpec::Container(spec) => spec,
            crate::ResourceSpec::Process(_) => panic!("expected a container"),
        };
        assert_eq!(spec.volumes.len(), 1, "exactly one data volume expected");
        let binding = spec.volumes.into_iter().next().expect("one binding");
        (binding.source, binding.target)
    }

    fn named(source: VolumeSource) -> String {
        match source {
            VolumeSource::Named(name) => name,
            other => panic!("expected a named volume, got {other:?}"),
        }
    }

    #[test]
    fn managed_volume_names_never_collide_across_projects() {
        assert_ne!(
            managed_volume_name("a_b", "c"),
            managed_volume_name("a", "b_c")
        );
        assert_eq!(managed_volume_name("p", "db"), "lightshuttle.p.db.data");
    }

    #[test]
    fn managed_volume_name_is_deterministic_and_project_scoped() {
        assert_eq!(
            managed_volume_name("p", "db"),
            managed_volume_name("p", "db")
        );
        assert_ne!(
            managed_volume_name("p", "db"),
            managed_volume_name("q", "db")
        );
        assert_eq!(managed_volume_name("p", "db"), "lightshuttle.p.db.data");
    }

    #[test]
    fn postgres_without_volume_binds_the_managed_named_volume() {
        let kind = manifest("    postgres:\n      version: '16'\n");
        let (source, target) = only_binding(&kind);
        assert_eq!(named(source), "lightshuttle.p.db.data");
        assert_eq!(target, POSTGRES_TARGET);
    }

    #[test]
    fn postgres_volume_true_equals_unset() {
        let unset = manifest("    postgres:\n      version: '16'\n");
        let explicit = manifest("    postgres:\n      version: '16'\n      volume: true\n");
        assert_eq!(
            named(only_binding(&unset).0),
            named(only_binding(&explicit).0)
        );
        assert_eq!(named(only_binding(&explicit).0), "lightshuttle.p.db.data");
    }

    #[test]
    fn redis_without_volume_binds_the_managed_named_volume() {
        let kind = manifest("    redis:\n      version: '7'\n");
        let (source, target) = only_binding(&kind);
        assert_eq!(named(source), "lightshuttle.p.db.data");
        assert_eq!(target, "/data");
    }

    #[test]
    fn explicit_named_volume_is_untouched() {
        let kind = manifest("    postgres:\n      version: '16'\n      volume: pgdata\n");
        assert_eq!(named(only_binding(&kind).0), "pgdata");
    }

    #[test]
    fn volume_false_binds_nothing() {
        let kind = manifest("    postgres:\n      version: '16'\n      volume: false\n");
        let resolved =
            from_resource(&InstanceScope::primary("p"), "db", &kind).expect("spec resolves");
        let crate::ResourceSpec::Container(spec) = resolved.spec else {
            panic!("expected a container");
        };
        assert!(spec.volumes.is_empty());
    }

    #[test]
    fn managed_name_is_stable_across_resolutions() {
        let kind = manifest("    postgres:\n      version: '16'\n");
        let first = named(only_binding(&kind).0);
        let second = named(only_binding(&kind).0);
        assert_eq!(first, second);
        assert_eq!(first, "lightshuttle.p.db.data");
    }
}
