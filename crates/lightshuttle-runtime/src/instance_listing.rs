//! The instances of a stack, as the labels on the daemon describe them.

use std::collections::{BTreeMap, HashMap};

use lightshuttle_spec::InstanceScope;
use tracing::warn;

use crate::docker::ManagedContainer;
use crate::error::{Result, RuntimeError};

/// One instance of a stack that has containers or a network on the daemon.
#[derive(Debug, Clone)]
pub struct ListedInstance {
    /// Which instance it is. For a fork, [`InstanceScope::worktree`] is the
    /// directory it was started from, whichever one the caller runs in.
    pub scope: InstanceScope,
    /// Its containers, running or not, sorted by resource name. Empty while
    /// the instance is starting its first one.
    pub containers: Vec<ManagedContainer>,
}

/// Groups the objects of a stack by instance: the primary first, then the
/// forks by key.
///
/// Each object comes with its labels, and with a container when it is one. An
/// object whose labels do not describe an instance is left out, with a warning.
pub(crate) fn group_by_instance(
    objects: impl IntoIterator<Item = (HashMap<String, String>, Option<ManagedContainer>)>,
) -> Vec<ListedInstance> {
    let mut instances: BTreeMap<String, ListedInstance> = BTreeMap::new();
    for (labels, container) in objects {
        let Some(scope) = InstanceScope::from_labels(&labels) else {
            warn!(?labels, "ignoring an object whose labels name no instance");
            continue;
        };
        // The name of the primary is a prefix of the one of every fork, so the
        // order of the names is the one wanted.
        instances
            .entry(scope.effective_name())
            .or_insert_with(|| ListedInstance {
                scope,
                containers: Vec::new(),
            })
            .containers
            .extend(container);
    }
    let mut instances: Vec<_> = instances.into_values().collect();
    for instance in &mut instances {
        instance
            .containers
            .sort_by(|left, right| left.resource.cmp(&right.resource));
    }
    instances
}

/// Refuses an object of a fork that has the same key as `scope` and was
/// started from another directory.
///
/// # Errors
///
/// Returns [`crate::RuntimeError::InstanceKeyTaken`] in that case.
pub(crate) fn refuse_other_worktree(
    scope: &InstanceScope,
    labels: &HashMap<String, String>,
) -> Result<()> {
    match scope.other_worktree(labels) {
        Some(directory) => Err(RuntimeError::InstanceKeyTaken {
            instance: scope.effective_name(),
            directory: directory.to_path_buf(),
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use lightshuttle_spec::{InstanceKey, LABEL_WORKTREE};

    use super::*;
    use crate::runtime::{ContainerStatus, ResourceId};

    fn fork(key: &str, directory: &str) -> InstanceScope {
        let key = InstanceKey::parse(key).expect("valid key");
        InstanceScope::keyed("shop", key, PathBuf::from(directory))
    }

    fn container_of(
        scope: &InstanceScope,
        resource: &str,
    ) -> (HashMap<String, String>, Option<ManagedContainer>) {
        let container = ManagedContainer {
            id: ResourceId::new(scope.container_name(resource)),
            resource: resource.to_owned(),
            status: ContainerStatus::Running,
            instance: None,
        };
        (scope.resource_labels(resource), Some(container))
    }

    #[test]
    fn objects_are_grouped_by_instance_with_the_primary_first() {
        let primary = InstanceScope::primary("shop");
        let (first, second) = (fork("a", "/w/a"), fork("b", "/w/b"));

        let instances = group_by_instance([
            container_of(&second, "db"),
            container_of(&first, "db"),
            (first.labels(), None),
            container_of(&primary, "db"),
            container_of(&first, "api"),
        ]);

        let summary: Vec<_> = instances
            .iter()
            .map(|instance| {
                let resources: Vec<_> = instance
                    .containers
                    .iter()
                    .map(|container| container.resource.as_str())
                    .collect();
                (instance.scope.effective_name(), resources)
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("shop".to_owned(), vec!["db"]),
                ("shop.a".to_owned(), vec!["api", "db"]),
                ("shop.b".to_owned(), vec!["db"]),
            ]
        );
        assert_eq!(instances[1].scope.worktree(), Some(Path::new("/w/a")));
    }

    #[test]
    fn an_instance_with_only_a_network_is_listed() {
        let instances = group_by_instance([(fork("a", "/w/a").labels(), None)]);

        assert_eq!(instances.len(), 1);
        assert!(instances[0].containers.is_empty());
    }

    #[test]
    fn an_object_with_incomplete_labels_is_left_out() {
        let mut labels = fork("a", "/w/a").labels();
        labels.remove(LABEL_WORKTREE);

        assert!(group_by_instance([(labels, None)]).is_empty());
    }
}
