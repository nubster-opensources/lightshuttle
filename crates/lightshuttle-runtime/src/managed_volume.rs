//! Which volumes are managed by LightShuttle, and who owns them.

use std::collections::HashMap;

use lightshuttle_spec::InstanceScope;

use crate::docker::{LABEL_PROJECT, LABEL_RESOURCE};
use crate::error::{Result, RuntimeError};
use crate::instance_listing::refuse_other_worktree;

/// A data volume LightShuttle created for a managed resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedVolume {
    /// Name of the volume on the daemon.
    pub name: String,
    /// Project the volume belongs to, read from its label.
    pub project: String,
    /// Resource the volume belongs to, read from its label.
    pub resource: String,
}

/// Whether the named volume `name`, bound by `resource` of the instance
/// `scope` describes, is the one LightShuttle derives and therefore manages.
///
/// Only the exact derived name is managed: a volume the user named, whatever
/// its prefix, is never labelled and never deleted by `down --volumes`.
#[must_use]
pub(crate) fn is_managed_binding(scope: &InstanceScope, resource: &str, name: &str) -> bool {
    name == scope.managed_volume_name(resource)
}

/// Checks that an existing volume named like a managed one is owned by
/// `resource` of the instance `scope` describes, according to its `labels`.
///
/// # Errors
///
/// Returns [`crate::RuntimeError::ManagedVolumeNotLabelled`] when the labels
/// naming the project or the resource are missing, and
/// [`crate::RuntimeError::ManagedVolumeOwnedByAnother`] when they name another
/// instance or another resource, and [`crate::RuntimeError::InstanceKeyTaken`]
/// when they name a fork with the same key started from another directory.
pub(crate) fn check_volume_owner(
    name: &str,
    labels: &HashMap<String, String>,
    scope: &InstanceScope,
    resource: &str,
) -> Result<()> {
    let (Some(owner_project), Some(owner_resource)) =
        (labels.get(LABEL_PROJECT), labels.get(LABEL_RESOURCE))
    else {
        return Err(RuntimeError::ManagedVolumeNotLabelled {
            name: name.to_owned(),
        });
    };
    refuse_other_worktree(scope, labels)?;
    if scope.owns(labels) && owner_resource == resource {
        return Ok(());
    }
    Err(RuntimeError::ManagedVolumeOwnedByAnother {
        name: name.to_owned(),
        project: owner_project.clone(),
        resource: owner_resource.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use lightshuttle_spec::{InstanceKey, InstanceScope, managed_volume_name};

    use super::{check_volume_owner, is_managed_binding};
    use crate::docker::{LABEL_PROJECT, LABEL_RESOURCE};
    use crate::error::RuntimeError;

    fn shop() -> InstanceScope {
        InstanceScope::primary("shop")
    }

    fn labels(project: &str, resource: &str) -> HashMap<String, String> {
        let mut labels = HashMap::new();
        labels.insert(LABEL_PROJECT.to_owned(), project.to_owned());
        labels.insert(LABEL_RESOURCE.to_owned(), resource.to_owned());
        labels
    }

    #[test]
    fn a_user_volume_with_the_prefix_is_not_managed() {
        assert!(!is_managed_binding(&shop(), "db", "lightshuttle_cache"));
        assert!(!is_managed_binding(&shop(), "db", "lightshuttle.cache"));
        assert!(!is_managed_binding(
            &shop(),
            "db",
            &managed_volume_name("shop", "other")
        ));
        assert!(is_managed_binding(
            &shop(),
            "db",
            &managed_volume_name("shop", "db")
        ));
    }

    #[test]
    fn a_managed_name_owned_by_another_project_is_refused() {
        let name = managed_volume_name("shop", "db");

        let result = check_volume_owner(&name, &labels("other", "db"), &shop(), "db");
        assert!(
            matches!(
                result,
                Err(RuntimeError::ManagedVolumeOwnedByAnother { .. })
            ),
            "got {result:?}"
        );

        let result = check_volume_owner(&name, &labels("shop", "cache"), &shop(), "db");
        assert!(result.is_err(), "another resource must be refused");

        assert!(check_volume_owner(&name, &labels("shop", "db"), &shop(), "db").is_ok());
    }

    #[test]
    fn the_data_of_a_fork_is_refused_to_another_directory() {
        let fork_in = |directory: &str| {
            let key = InstanceKey::parse("k").expect("valid key");
            InstanceScope::keyed("shop", key, PathBuf::from(directory))
        };
        let first = fork_in("/w/a");
        let name = first.managed_volume_name("db");
        let labels = first.resource_labels("db");

        assert!(check_volume_owner(&name, &labels, &first, "db").is_ok());
        let result = check_volume_owner(&name, &labels, &fork_in("/w/b"), "db");
        assert!(
            matches!(
                &result,
                Err(RuntimeError::InstanceKeyTaken { instance, directory })
                    if instance == "shop.k" && directory == Path::new("/w/a")
            ),
            "got {result:?}"
        );
    }

    #[test]
    fn a_managed_name_without_labels_is_refused_by_its_name() {
        let name = managed_volume_name("shop", "db");

        let result = check_volume_owner(&name, &HashMap::new(), &shop(), "db");

        assert!(
            matches!(
                result,
                Err(RuntimeError::ManagedVolumeNotLabelled { name: ref refused })
                    if *refused == name
            ),
            "got {result:?}"
        );
    }
}
