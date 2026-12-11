//! Removal of the managed volumes of a project, reporting partial progress.

use crate::docker::DockerRuntime;
use crate::error::{Result, RuntimeError};
use crate::managed_volume::ManagedVolume;

/// Outcome of discarding the managed volumes of a project: what was removed,
/// and the first failure if any.
#[derive(Debug)]
pub struct DiscardedVolumes {
    /// Volumes removed, in removal order, including those after a failure.
    pub removed: Vec<ManagedVolume>,
    /// The first removal failure, when one happened.
    pub failure: Option<RuntimeError>,
}

/// The daemon operations discarding needs, so that it can be tested without
/// a daemon.
pub(crate) trait VolumeStore {
    /// Lists the managed volumes of `project`.
    async fn list_managed_volumes(&self, project: &str) -> Result<Vec<ManagedVolume>>;

    /// Removes one volume. An absent volume is `Ok`.
    async fn remove_volume(&self, name: &str) -> Result<()>;
}

impl VolumeStore for DockerRuntime {
    async fn list_managed_volumes(&self, project: &str) -> Result<Vec<ManagedVolume>> {
        DockerRuntime::list_managed_volumes(self, project).await
    }

    async fn remove_volume(&self, name: &str) -> Result<()> {
        DockerRuntime::remove_volume(self, name).await
    }
}

/// Removes every managed volume of `project` it can, keeping going past a
/// failure and reporting both what was removed and the first failure.
pub(crate) async fn discard_volumes(store: &impl VolumeStore, project: &str) -> DiscardedVolumes {
    let mut outcome = DiscardedVolumes {
        removed: Vec::new(),
        failure: None,
    };
    let volumes = match store.list_managed_volumes(project).await {
        Ok(volumes) => volumes,
        Err(error) => {
            outcome.failure = Some(error);
            return outcome;
        }
    };
    for volume in volumes {
        match store.remove_volume(&volume.name).await {
            Ok(()) => outcome.removed.push(volume),
            Err(error) => {
                outcome.failure.get_or_insert(error);
            }
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::{VolumeStore, discard_volumes};
    use crate::error::{Result, RuntimeError};
    use crate::managed_volume::ManagedVolume;

    struct FakeStore {
        volumes: Vec<ManagedVolume>,
        failing: &'static str,
        attempted: Mutex<Vec<String>>,
    }

    impl VolumeStore for FakeStore {
        async fn list_managed_volumes(&self, _project: &str) -> Result<Vec<ManagedVolume>> {
            Ok(self.volumes.clone())
        }

        async fn remove_volume(&self, name: &str) -> Result<()> {
            self.attempted
                .lock()
                .expect("attempts lock")
                .push(name.to_owned());
            if name == self.failing {
                return Err(RuntimeError::RemoveVolume {
                    name: name.to_owned(),
                    source: bollard::errors::Error::DockerResponseServerError {
                        status_code: 500,
                        message: "refused".to_owned(),
                    },
                });
            }
            Ok(())
        }
    }

    fn volume(resource: &str) -> ManagedVolume {
        ManagedVolume {
            name: lightshuttle_spec::managed_volume_name("shop", resource),
            project: "shop".to_owned(),
            resource: resource.to_owned(),
        }
    }

    #[tokio::test]
    async fn discard_reports_and_erases_what_it_removed_before_a_failure() {
        let store = FakeStore {
            volumes: vec![volume("db"), volume("cache"), volume("queue")],
            failing: "lightshuttle.shop.cache.data",
            attempted: Mutex::new(Vec::new()),
        };

        let outcome = discard_volumes(&store, "shop").await;

        // The failing volume sits in the middle: one removed before it, one
        // after, so stopping at the first failure would lose `queue`.
        assert_eq!(outcome.removed, vec![volume("db"), volume("queue")]);
        assert_eq!(
            *store.attempted.lock().expect("attempts lock"),
            vec![
                "lightshuttle.shop.db.data".to_owned(),
                "lightshuttle.shop.cache.data".to_owned(),
                "lightshuttle.shop.queue.data".to_owned(),
            ]
        );
        assert!(
            matches!(
                outcome.failure,
                Some(RuntimeError::RemoveVolume { ref name, .. })
                    if name == "lightshuttle.shop.cache.data"
            ),
            "got {:?}",
            outcome.failure
        );
    }
}
