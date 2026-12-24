//! The scope of one running instance of a stack: the single source of every
//! runtime name, label, ownership check and state path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::key::InstanceKey;
use super::labels::{LABEL_INSTANCE, LABEL_PROJECT, LABEL_RESOURCE, LABEL_STACK, LABEL_WORKTREE};
use crate::managed_volume;

/// Prefix of the Docker volumes a fork derives from a user-declared named
/// volume. It never starts with the managed volume prefix, so the two kinds
/// cannot be mistaken for one another.
const FORK_NAMED_VOLUME_PREFIX: &str = "lightshuttle-vol.";

/// Which instance of a stack a scope describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instance {
    /// The instance every manifest owns by default; its names are the ones
    /// LightShuttle has always used.
    Primary,
    /// A fork running next to the primary, told apart by its key.
    Keyed(InstanceKey),
}

/// A project and the instance of it being run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceScope {
    project: String,
    instance: Instance,
    worktree: Option<PathBuf>,
}

impl InstanceScope {
    /// Scope of the primary instance of `project`.
    #[must_use]
    pub fn primary(project: &str) -> Self {
        Self {
            project: project.to_string(),
            instance: Instance::Primary,
            worktree: None,
        }
    }

    /// Scope of the fork of `project` identified by `key`, started from
    /// `worktree`.
    #[must_use]
    pub fn keyed(project: &str, key: InstanceKey, worktree: PathBuf) -> Self {
        Self {
            project: project.to_string(),
            instance: Instance::Keyed(key),
            worktree: Some(worktree),
        }
    }

    /// Scope an object belongs to, read back from the `labels` that
    /// [`InstanceScope::labels`] wrote on it.
    ///
    /// `None` when the labels do not describe an instance: the project label
    /// is missing, or those of a fork are incomplete, invalid, or contradict
    /// the project label.
    #[must_use]
    pub fn from_labels(labels: &HashMap<String, String>) -> Option<Self> {
        let project = labels.get(LABEL_PROJECT)?;
        let scope = match (labels.get(LABEL_STACK), labels.get(LABEL_INSTANCE)) {
            (None, None) => Self::primary(project),
            (Some(stack), Some(key)) => Self::keyed(
                stack,
                InstanceKey::parse(key).ok()?,
                PathBuf::from(labels.get(LABEL_WORKTREE)?),
            ),
            _ => return None,
        };
        scope.owns(labels).then_some(scope)
    }

    /// Name of the project declared by the manifest.
    #[must_use]
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Which instance this scope describes.
    #[must_use]
    pub fn instance(&self) -> &Instance {
        &self.instance
    }

    /// Directory a fork was started from. `None` for the primary instance,
    /// whose objects do not record it.
    #[must_use]
    pub fn worktree(&self) -> Option<&Path> {
        self.worktree.as_deref()
    }

    /// Whether this scope is the primary instance.
    #[must_use]
    pub fn is_primary(&self) -> bool {
        matches!(self.instance, Instance::Primary)
    }

    /// Whether host ports are remapped to free ports (true for a fork).
    #[must_use]
    pub fn remaps_host_ports(&self) -> bool {
        !self.is_primary()
    }

    /// `<project>` for the primary, `<project>.<key>` for a fork.
    #[must_use]
    pub fn effective_name(&self) -> String {
        match &self.instance {
            Instance::Primary => self.project.clone(),
            Instance::Keyed(key) => format!("{}.{key}", self.project),
        }
    }

    /// Name of the container of `resource`.
    #[must_use]
    pub fn container_name(&self, resource: &str) -> String {
        format!("{}_{resource}", self.effective_name())
    }

    /// Tag of the image built for `resource`.
    #[must_use]
    pub fn image_tag(&self, resource: &str) -> String {
        format!("lightshuttle/{}_{resource}:dev", self.effective_name())
    }

    /// Name of the data volume managed for `resource`.
    #[must_use]
    pub fn managed_volume_name(&self, resource: &str) -> String {
        managed_volume::managed_volume_name(&self.effective_name(), resource)
    }

    /// Docker name of a named volume declared by the manifest: unchanged for
    /// the primary, prefixed and scoped to the fork otherwise.
    #[must_use]
    pub fn named_volume_name(&self, volume: &str) -> String {
        match &self.instance {
            Instance::Primary => volume.to_string(),
            Instance::Keyed(_) => {
                format!(
                    "{FORK_NAMED_VOLUME_PREFIX}{}.{volume}",
                    self.effective_name()
                )
            }
        }
    }

    /// Labels set on the network and the volumes of this instance.
    #[must_use]
    pub fn labels(&self) -> HashMap<String, String> {
        let mut labels = HashMap::new();
        labels.insert(LABEL_PROJECT.to_string(), self.effective_name());
        if let Instance::Keyed(key) = &self.instance {
            labels.insert(LABEL_STACK.to_string(), self.project.clone());
            labels.insert(LABEL_INSTANCE.to_string(), key.to_string());
            if let Some(worktree) = &self.worktree {
                labels.insert(
                    LABEL_WORKTREE.to_string(),
                    worktree.to_string_lossy().into_owned(),
                );
            }
        }
        labels
    }

    /// Labels set on the container of `resource`.
    #[must_use]
    pub fn resource_labels(&self, resource: &str) -> HashMap<String, String> {
        let mut labels = self.labels();
        labels.insert(LABEL_RESOURCE.to_string(), resource.to_string());
        labels
    }

    /// Whether an object carrying `labels` belongs to this instance: its
    /// project label is the effective name, nothing else is consulted.
    #[must_use]
    pub fn owns(&self, labels: &HashMap<String, String>) -> bool {
        labels
            .get(LABEL_PROJECT)
            .is_some_and(|project| *project == self.effective_name())
    }

    /// Directory of the fork that already uses this effective name, when
    /// `labels` belong to one started from somewhere else.
    ///
    /// A key given by hand can be given twice, from two worktrees. The two
    /// forks would own the same objects, each with a state directory of its
    /// own, so neither supervisor would see the other. Paths are compared as
    /// written: pass a resolved one to [`InstanceScope::keyed`].
    #[must_use]
    pub fn other_worktree<'a>(&self, labels: &'a HashMap<String, String>) -> Option<&'a Path> {
        let own = self.worktree()?;
        labels
            .get(LABEL_WORKTREE)
            .filter(|_| self.owns(labels))
            .map(Path::new)
            .filter(|recorded| recorded.to_string_lossy() != own.to_string_lossy())
    }

    /// Directory holding the state of this instance under `root`.
    #[must_use]
    pub fn state_directory(&self, root: &Path) -> PathBuf {
        root.join(".lightshuttle").join(self.effective_name())
    }
}
